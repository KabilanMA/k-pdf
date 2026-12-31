//! Pure-Rust Piper VITS neural TTS engine running on `rten 0.24`.
//!
//! Runs compact (~60 MB) VITS ONNX voices from `rhasspy/piper-voices` directly
//! on `rten`. Phonemizes text into IPA via `espeak-ng --ipa -q` (preserving
//! clause punctuation so intonation rises on questions and pauses at commas
//! and sentence boundaries), with a lightweight built-in fallback if
//! `espeak-ng` is not installed.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};

use rten::{Model, Value, ValueOrView};
use rten_tensor::{AsView, NdTensor};

use super::SynthesizedAudio;
use super::catalog::VoiceModelId;

struct PiperConfig {
    sample_rate: u32,
    espeak_voice: String,
    noise_scale: f32,
    length_scale: f32,
    noise_w: f32,
    phoneme_id_map: HashMap<char, Vec<i32>>,
}

pub struct PiperTts {
    model: Model,
    config: PiperConfig,
}

impl PiperTts {
    pub fn load(voices_dir: &Path, id: VoiceModelId) -> Result<Self, String> {
        let spec = id.spec();
        let onnx_file = spec
            .files
            .iter()
            .find(|f| f.name.ends_with(".onnx"))
            .ok_or_else(|| format!("No .onnx file configured for {}", spec.name))?;
        let json_file = spec
            .files
            .iter()
            .find(|f| f.name.ends_with(".onnx.json"))
            .ok_or_else(|| format!("No .onnx.json file configured for {}", spec.name))?;

        let onnx_path = voices_dir.join(onnx_file.name);
        let json_path = voices_dir.join(json_file.name);

        let json_text = std::fs::read_to_string(&json_path)
            .map_err(|e| format!("Could not read {}: {e}", json_path.display()))?;
        let config = parse_piper_config(&json_text)?;
        let model = Model::load_file(&onnx_path)
            .map_err(|e| format!("Could not load {}: {e}", onnx_path.display()))?;

        Ok(PiperTts { model, config })
    }

    pub fn synthesize(&self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        let speed = speed.clamp(0.5, 2.2);
        let phonemes = phonemize(text, &self.config.espeak_voice);
        let ids = phonemes_to_ids(&phonemes, &self.config.phoneme_id_map);
        if ids.len() <= 3 {
            return Ok(SynthesizedAudio { sample_rate: self.config.sample_rate, samples: Vec::new() });
        }

        let seq_len = ids.len();
        let input = NdTensor::from_data([1, seq_len], ids);
        let lengths = NdTensor::from_data([1], vec![seq_len as i32]);
        let scales = NdTensor::from_data(
            [3],
            vec![
                self.config.noise_scale,
                self.config.length_scale / speed,
                self.config.noise_w,
            ],
        );

        let in_id = self.model.node_id("input").map_err(|e| format!("piper input: {e}"))?;
        let len_id = self.model.node_id("input_lengths").map_err(|e| format!("piper input_lengths: {e}"))?;
        let scales_id = self.model.node_id("scales").map_err(|e| format!("piper scales: {e}"))?;
        let out_id = self.model.node_id("output").map_err(|e| format!("piper output: {e}"))?;

        let outputs = self
            .model
            .run(
                vec![
                    (in_id, ValueOrView::View(input.view().into())),
                    (len_id, ValueOrView::View(lengths.view().into())),
                    (scales_id, ValueOrView::View(scales.view().into())),
                ],
                &[out_id],
                None,
            )
            .map_err(|e| format!("Piper synthesis failed: {e}"))?;

        let wav_f32: Vec<f32> = match &outputs[0] {
            Value::FloatTensor(t) => t.iter().copied().collect(),
            other => return Err(format!("Unexpected Piper output type: {other:?}")),
        };
        let samples: Vec<i16> = wav_f32
            .iter()
            .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect();

        Ok(SynthesizedAudio { sample_rate: self.config.sample_rate, samples })
    }
}

/// Converts text to IPA phonemes while preserving clause punctuation (`,`, `;`,
/// `:`, `.`, `!`, `?`) so VITS produces natural prosody and pauses.
fn phonemize(text: &str, voice: &str) -> String {
    let mut out = String::new();
    let mut clause = String::new();
    for ch in text.chars() {
        if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?') {
            let trimmed = clause.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&espeak_ipa(trimmed, voice));
            }
            clause.clear();
            out.push(ch);
        } else {
            clause.push(ch);
        }
    }
    let trimmed = clause.trim();
    if !trimmed.is_empty() {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&espeak_ipa(trimmed, voice));
    }
    out
}

fn espeak_ipa(clause: &str, voice: &str) -> String {
    let output = Command::new("espeak-ng")
        .args(["--ipa", "-q", "-v", voice, "--", clause])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    if let Ok(out) = output
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        // Strip zero-width joiners and tie bars that espeak inserts in diphthongs/affricates.
        return raw
            .replace(['\u{200D}', '\u{0361}', '\u{035C}', '\n', '\r'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    // Lightweight fallback if espeak-ng is unavailable: lowercase letters + basic digraphs.
    clause
        .to_ascii_lowercase()
        .replace("tion", "ʃən")
        .replace("sh", "ʃ")
        .replace("ch", "tʃ")
        .replace("th", "θ")
        .replace("ng", "ŋ")
}

fn phonemes_to_ids(phonemes: &str, map: &HashMap<char, Vec<i32>>) -> Vec<i32> {
    let pad = map.get(&'_').and_then(|v| v.first().copied()).unwrap_or(0);
    let bos = map.get(&'^').and_then(|v| v.first().copied()).unwrap_or(1);
    let eos = map.get(&'$').and_then(|v| v.first().copied()).unwrap_or(2);

    let mut ids = Vec::with_capacity(phonemes.len() * 2 + 4);
    ids.push(bos);
    ids.push(pad);
    for ch in phonemes.chars() {
        if let Some(mapped) = map.get(&ch) {
            for &id in mapped {
                ids.push(id);
                ids.push(pad);
            }
        }
    }
    ids.push(eos);
    ids
}

fn parse_piper_config(json: &str) -> Result<PiperConfig, String> {
    let sample_rate = find_json_f32(json, "\"sample_rate\"").map_or(22_050, |v| v as u32);
    let noise_scale = find_json_f32(json, "\"noise_scale\"").unwrap_or(0.667);
    let length_scale = find_json_f32(json, "\"length_scale\"").unwrap_or(1.0);
    let noise_w = find_json_f32(json, "\"noise_w\"").unwrap_or(0.8);
    let espeak_voice = find_json_string(json, "\"voice\"").unwrap_or_else(|| "en-us".into());
    let phoneme_id_map = parse_phoneme_id_map(json)?;
    Ok(PiperConfig {
        sample_rate,
        espeak_voice,
        noise_scale,
        length_scale,
        noise_w,
        phoneme_id_map,
    })
}

fn find_json_f32(json: &str, key: &str) -> Option<f32> {
    let pos = json.find(key)? + key.len();
    let rest = json[pos..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(rest.len());
    rest[..end].parse::<f32>().ok()
}

fn find_json_string(json: &str, key: &str) -> Option<String> {
    let pos = json.find(key)? + key.len();
    let rest = json[pos..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn parse_phoneme_id_map(json: &str) -> Result<HashMap<char, Vec<i32>>, String> {
    let pos = json
        .find("\"phoneme_id_map\"")
        .ok_or_else(|| "Missing phoneme_id_map in Piper config".to_string())?;
    let rest = &json[pos..];
    let brace = rest.find('{').ok_or_else(|| "Malformed phoneme_id_map".to_string())?;
    let body = &rest[brace + 1..];
    let end = body.find('}').ok_or_else(|| "Unterminated phoneme_id_map".to_string())?;
    let body = &body[..end];

    let mut map = HashMap::new();
    let mut i = 0;
    let bytes = body.as_bytes();
    while i < bytes.len() {
        let Some(q1) = body[i..].find('"') else { break };
        let key_start = i + q1 + 1;
        let (key_str, after_key) = parse_json_str_body(body, key_start)?;
        let Some(lb) = body[after_key..].find('[') else { break };
        let arr_start = after_key + lb + 1;
        let Some(rb) = body[arr_start..].find(']') else { break };
        let arr_str = &body[arr_start..arr_start + rb];
        let vals: Vec<i32> = arr_str
            .split(',')
            .filter_map(|p| p.trim().parse::<i32>().ok())
            .collect();
        if let Some(ch) = key_str.chars().next()
            && !vals.is_empty()
        {
            map.insert(ch, vals);
        }
        i = arr_start + rb + 1;
    }
    if map.is_empty() {
        return Err("Empty phoneme_id_map in Piper config".into());
    }
    Ok(map)
}

fn parse_json_str_body(s: &str, start: usize) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut i = start;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'"' {
            return Ok((out, i + 1));
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'"' => {
                    out.push('"');
                    i += 2;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                }
                b'u' if i + 6 <= bytes.len() => {
                    if let Ok(code) = u32::from_str_radix(&s[i + 2..i + 6], 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                    i += 6;
                }
                _ => {
                    i += 2;
                }
            }
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Err("Unterminated JSON string in Piper config".into())
}
