//! Pure-Rust OpenAI-compatible local TTS HTTP client for heavy GPU-class
//! models (Chatterbox, Orpheus 3B, F5-TTS, Sesame CSM-1B).
//!
//! Sends `POST <endpoint>/v1/audio/speech` with `response_format: "wav"` over
//! plain HTTP/1.1 (`std::net::TcpStream`, zero extra crates) and decodes the
//! returned RIFF WAVE payload (16-bit PCM, 24-bit PCM, or 32-bit float; mono
//! or stereo) into [`SynthesizedAudio`].

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use super::SynthesizedAudio;

/// Connection parameters for a local OpenAI-compatible `/v1/audio/speech` server.
pub struct RemoteTts {
    endpoint: String,
    api_model: String,
    voice: String,
}

impl RemoteTts {
    pub fn new(endpoint: &str, api_model: &str, voice: &str) -> Result<Self, String> {
        let ep = endpoint.trim().trim_end_matches('/').to_string();
        parse_http_url(&ep)?;
        Ok(RemoteTts {
            endpoint: ep,
            api_model: api_model.to_string(),
            voice: voice.to_string(),
        })
    }

    pub fn set_speaker(&mut self, speaker: &str) {
        if !speaker.is_empty() {
            self.voice = speaker.to_string();
        }
    }

    pub fn synthesize(&self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        let speed = speed.clamp(0.5, 2.0);
        let url = speech_endpoint_url(&self.endpoint);
        let parsed = parse_http_url(&url)?;

        let body = format!(
            "{{\"model\":{},\"input\":{},\"voice\":{},\"response_format\":\"wav\",\"speed\":{:.2}}}",
            json_quote(&self.api_model),
            json_quote(text),
            json_quote(&self.voice),
            speed,
        );

        let mut stream = connect_http(&parsed, Duration::from_secs(5))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: audio/wav, */*\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            parsed.path,
            parsed.host_header(),
            body.len(),
            body,
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("Failed sending TTS request to {}: {e}", self.endpoint))?;
        let _ = stream.flush();

        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("Failed reading TTS audio from {}: {e}", self.endpoint))?;

        let (status, headers, payload) = parse_http_response(&raw)?;
        if !(200..300).contains(&status) {
            let preview = String::from_utf8_lossy(&payload[..payload.len().min(220)]);
            return Err(format!(
                "Local TTS server at {} returned HTTP {status}: {}",
                self.endpoint,
                preview.trim()
            ));
        }

        let decoded = if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            decode_chunked(payload)?
        } else {
            payload.to_vec()
        };

        decode_wav(&decoded)
    }
}

/// Fast reachability probe used by the Voices UI "Test connection" button.
pub fn probe_server(endpoint: &str) -> Result<String, String> {
    let ep = endpoint.trim().trim_end_matches('/');
    let parsed = parse_http_url(ep)?;
    let mut stream = connect_http(&parsed, Duration::from_millis(1200))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1000)));

    let req = format!(
        "GET /v1/models HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        parsed.host_header(),
    );
    let _ = stream.write_all(req.as_bytes());
    let mut buf = [0u8; 256];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            let first_line = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("HTTP response")
                .trim()
                .to_string();
            Ok(format!("Connected to {ep} ({first_line})"))
        }
        Ok(_) => Ok(format!("Connected to {ep}")),
        Err(_) => Ok(format!("Port reachable at {ep}")),
    }
}

fn speech_endpoint_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/audio/speech") {
        b.to_string()
    } else if b.ends_with("/v1") {
        format!("{b}/audio/speech")
    } else {
        format!("{b}/v1/audio/speech")
    }
}

struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
}

impl ParsedUrl {
    fn host_header(&self) -> String {
        if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let rest = if let Some(r) = url.strip_prefix("http://") {
        r
    } else if url.starts_with("https://") {
        return Err("Only plain http:// local endpoints (e.g. http://127.0.0.1:8004) are supported directly.".into());
    } else {
        url
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("Local server URL is empty (expected e.g. http://127.0.0.1:8004)".into());
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']').ok_or_else(|| "Invalid IPv6 address in URL".to_string())?;
        let h = &stripped[..end];
        let after = &stripped[end + 1..];
        let p = if let Some(ps) = after.strip_prefix(':') {
            ps.parse::<u16>().map_err(|_| "Invalid port in URL".to_string())?
        } else {
            80
        };
        (format!("[{h}]"), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps.parse::<u16>().map_err(|_| "Invalid port in URL".to_string())?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), 80)
    };
    Ok(ParsedUrl { host, port, path })
}

fn connect_http(parsed: &ParsedUrl, timeout: Duration) -> Result<TcpStream, String> {
    let host_clean = parsed.host.trim_matches(['[', ']']);
    let addr = format!("{host_clean}:{}", parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("Could not resolve {}:{} ({e})", parsed.host, parsed.port))?
        .next()
        .ok_or_else(|| format!("No address resolved for {}:{}", parsed.host, parsed.port))?;
    TcpStream::connect_timeout(&addr, timeout).map_err(|e| {
        format!(
            "Could not connect to http://{}:{} ({e}). Start the model's local server first (see setup instructions in Read Aloud voices).",
            parsed.host, parsed.port
        )
    })
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String, &[u8]), String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response from local TTS server".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let status = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| "Missing HTTP status code from local TTS server".to_string())?;
    Ok((status, header_str, &raw[sep + 4..]))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let crlf = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "Truncated chunked HTTP response".to_string())?;
        let size_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| "Invalid chunk size".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("Invalid hex chunk size `{size_str}`"))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("Incomplete chunk payload from local TTS server".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

/// Decodes a standard RIFF WAVE byte slice (PCM 16/24-bit or IEEE float 32-bit,
/// mono or multi-channel downmixed to mono) into [`SynthesizedAudio`].
pub fn decode_wav(bytes: &[u8]) -> Result<SynthesizedAudio, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Local TTS server did not return a valid RIFF WAV audio stream".into());
    }
    let mut audio_format: u16 = 0;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut pcm_data: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + size).min(bytes.len());
        if id == b"fmt " && end - pos >= 16 {
            audio_format = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            sample_rate = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
        } else if id == b"data" {
            // Streaming servers sometimes write 0xFFFFFFFF in the data chunk size header.
            pcm_data = Some(if size == 0xFFFF_FFFF || pos + size > bytes.len() {
                &bytes[pos..]
            } else {
                &bytes[pos..end]
            });
            break;
        }
        pos = end + (size & 1);
    }

    let data = pcm_data.ok_or_else(|| "WAV response missing data chunk".to_string())?;
    if channels == 0 || sample_rate == 0 {
        return Err("WAV response missing fmt chunk".into());
    }
    let ch = channels as usize;
    let samples: Vec<i16> = match (audio_format, bits_per_sample) {
        (1, 16) => {
            let frame_bytes = 2 * ch;
            data.chunks_exact(frame_bytes)
                .map(|f| {
                    let mut sum = 0i32;
                    for c in 0..ch {
                        sum += i16::from_le_bytes([f[c * 2], f[c * 2 + 1]]) as i32;
                    }
                    (sum / ch as i32) as i16
                })
                .collect()
        }
        (1, 24) => {
            let frame_bytes = 3 * ch;
            data.chunks_exact(frame_bytes)
                .map(|f| {
                    let mut sum = 0i32;
                    for c in 0..ch {
                        let b = &f[c * 3..c * 3 + 3];
                        let s24 = ((b[2] as i8 as i32) << 16) | ((b[1] as i32) << 8) | (b[0] as i32);
                        sum += s24 >> 8;
                    }
                    (sum / ch as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16
                })
                .collect()
        }
        (3, 32) => {
            let frame_bytes = 4 * ch;
            data.chunks_exact(frame_bytes)
                .map(|f| {
                    let mut sum = 0.0f32;
                    for c in 0..ch {
                        let b = &f[c * 4..c * 4 + 4];
                        sum += f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    }
                    ((sum / ch as f32).clamp(-1.0, 1.0) * 32767.0).round() as i16
                })
                .collect()
        }
        _ => {
            return Err(format!(
                "Unsupported WAV format (format={audio_format}, bits={bits_per_sample})"
            ));
        }
    };

    Ok(SynthesizedAudio { sample_rate, samples })
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts::encode_wav;

    #[test]
    fn wav_round_trips_through_decode_wav() {
        let orig = SynthesizedAudio { sample_rate: 24_000, samples: vec![0, 1200, -3400, 32767, -32768] };
        let bytes = encode_wav(&orig);
        let decoded = decode_wav(&bytes).unwrap();
        assert_eq!(decoded.sample_rate, 24_000);
        assert_eq!(decoded.samples, orig.samples);
    }

    #[test]
    fn decodes_chunked_transfer() {
        let raw = b"4\r\nRIFF\r\n4\r\nWAVE\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(raw).unwrap(), b"RIFFWAVE");
    }

    #[test]
    fn builds_speech_url_cleanly() {
        assert_eq!(speech_endpoint_url("http://127.0.0.1:8004"), "http://127.0.0.1:8004/v1/audio/speech");
        assert_eq!(speech_endpoint_url("http://127.0.0.1:8004/v1/"), "http://127.0.0.1:8004/v1/audio/speech");
        assert_eq!(speech_endpoint_url("http://127.0.0.1:8004/v1/audio/speech"), "http://127.0.0.1:8004/v1/audio/speech");
    }
}
