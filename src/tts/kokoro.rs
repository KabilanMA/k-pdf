//! Pure-Rust Kokoro-82M v1.0 neural TTS engine running on `rten 0.24`.
//!
//! StyleTTS2 + iSTFTNet architecture (`24 kHz` studio speech, Apache-2.0):
//! - Single FP32 ONNX model (`kokoro-82m/model.onnx`, ~325 MB) using 100% standard
//!   ONNX operators (supported directly by `rten` with the `fft` feature).
//! - Voice style embeddings (`kokoro-82m/voices/<voice>.bin`, 510 × 256 `f32`).
//! - IPA phonemization via `espeak-ng` (preserving clause punctuation for natural
//!   cadence and stress), with a lightweight rule-based English fallback if
//!   `espeak-ng` is not installed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rten::{Model, Value, ValueOrView};
use rten_tensor::{AsView, NdTensor};

use super::SynthesizedAudio;

pub const SAMPLE_RATE: u32 = 24_000;
const STYLE_DIM: usize = 256;
const MAX_PHONEME_TOKENS: usize = 500;

struct VoiceStyle {
    name: String,
    /// Flattened `[num_rows, 256]` voice style embedding table.
    table: Vec<f32>,
    rows: usize,
}

pub struct KokoroTts {
    base_dir: PathBuf,
    model: Model,
    vocab: HashMap<char, i32>,
    style: VoiceStyle,
}

impl KokoroTts {
    pub fn load(voices_dir: &Path, speaker: &str) -> Result<Self, String> {
        let base_dir = voices_dir.join("kokoro-82m");
        let tok_path = base_dir.join("tokenizer.json");
        let tok_text = std::fs::read_to_string(&tok_path)
            .map_err(|e| format!("Could not read {}: {e}", tok_path.display()))?;
        let vocab = parse_kokoro_vocab(&tok_text)?;

        let model_path = base_dir.join("model.onnx");
        let model = Model::load_file(&model_path)
            .map_err(|e| format!("Could not load {}: {e}", model_path.display()))?;

        let speaker_id = if speaker.is_empty() { "af_heart" } else { speaker };
        let style = load_voice_style(&base_dir, speaker_id)?;

        Ok(KokoroTts { base_dir, model, vocab, style })
    }

    /// Switches Kokoro voice (`af_heart`, `af_bella`, `am_michael`, `bf_emma`, ...)
    /// without reloading ONNX weights.
    pub fn set_speaker(&mut self, speaker: &str) -> Result<(), String> {
        if self.style.name == speaker || speaker.is_empty() {
            return Ok(());
        }
        self.style = load_voice_style(&self.base_dir, speaker)?;
        Ok(())
    }

    pub fn synthesize(&self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        let speed = speed.clamp(0.5, 2.0);
        let espeak_voice = if self.style.name.starts_with("bf_") || self.style.name.starts_with("bm_") {
            "en-gb"
        } else {
            "en-us"
        };
        let phonemes = phonemize_kokoro(text, espeak_voice);
        let all_ids: Vec<i32> = phonemes
            .chars()
            .filter_map(|c| self.vocab.get(&c).copied())
            .collect();
        if all_ids.is_empty() {
            return Ok(SynthesizedAudio { sample_rate: SAMPLE_RATE, samples: Vec::new() });
        }

        let ids_in = self.model.node_id("input_ids").map_err(|e| format!("kokoro input_ids: {e}"))?;
        let style_in = self.model.node_id("style").map_err(|e| format!("kokoro style: {e}"))?;
        let speed_in = self.model.node_id("speed").map_err(|e| format!("kokoro speed: {e}"))?;
        let wav_out = self.model.node_id("waveform").map_err(|e| format!("kokoro waveform: {e}"))?;

        let mut samples = Vec::new();
        for chunk in chunk_tokens(&all_ids, MAX_PHONEME_TOKENS, self.vocab.get(&' ').copied()) {
            if chunk.is_empty() {
                continue;
            }
            let n_tokens = chunk.len();
            let mut padded = Vec::with_capacity(n_tokens + 2);
            padded.push(0);
            padded.extend_from_slice(chunk);
            padded.push(0);

            let row_idx = n_tokens.min(self.style.rows.saturating_sub(1));
            let style_slice = &self.style.table[row_idx * STYLE_DIM..(row_idx + 1) * STYLE_DIM];

            let input_ids = NdTensor::from_data([1, padded.len()], padded);
            let style_tensor = NdTensor::from_data([1, STYLE_DIM], style_slice.to_vec());
            let speed_tensor = NdTensor::from_data([1], vec![speed]);

            let outputs = self
                .model
                .run(
                    vec![
                        (ids_in, ValueOrView::View(input_ids.view().into())),
                        (style_in, ValueOrView::View(style_tensor.view().into())),
                        (speed_in, ValueOrView::View(speed_tensor.view().into())),
                    ],
                    &[wav_out],
                    None,
                )
                .map_err(|e| format!("Kokoro synthesis failed: {e}"))?;

            let wav_f32: Vec<f32> = match &outputs[0] {
                Value::FloatTensor(t) => t.iter().copied().collect(),
                other => return Err(format!("Unexpected Kokoro output type: {other:?}")),
            };
            samples.reserve(wav_f32.len());
            for s in wav_f32 {
                samples.push((s.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            }
        }

        Ok(SynthesizedAudio { sample_rate: SAMPLE_RATE, samples })
    }
}

fn chunk_tokens(tokens: &[i32], max_len: usize, space_id: Option<i32>) -> Vec<&[i32]> {
    if tokens.len() <= max_len {
        return vec![tokens];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < tokens.len() {
        let end = (start + max_len).min(tokens.len());
        if end < tokens.len()
            && let Some(sp) = space_id
            && let Some(rel) = tokens[start..end].iter().rposition(|&t| t == sp)
            && rel > max_len / 2
        {
            chunks.push(&tokens[start..start + rel]);
            start += rel + 1;
            continue;
        }
        chunks.push(&tokens[start..end]);
        start = end;
    }
    chunks
}

fn load_voice_style(base_dir: &Path, speaker: &str) -> Result<VoiceStyle, String> {
    let mut path = base_dir.join("voices").join(format!("{speaker}.bin"));
    let mut chosen = speaker.to_string();
    if !path.is_file() {
        path = base_dir.join("voices").join("af_heart.bin");
        chosen = "af_heart".into();
    }
    let bytes = std::fs::read(&path)
        .map_err(|e| format!("Could not read Kokoro voice {}: {e}", path.display()))?;
    if bytes.len() < STYLE_DIM * 4 || bytes.len() % (STYLE_DIM * 4) != 0 {
        return Err(format!(
            "Invalid Kokoro voice embedding size ({} bytes) in {}",
            bytes.len(),
            path.display()
        ));
    }
    let mut table = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        table.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rows = table.len() / STYLE_DIM;
    Ok(VoiceStyle { name: chosen, table, rows })
}

/// Converts text into Kokoro-compatible IPA phonemes, preserving clause punctuation
/// so StyleTTS2 generates natural intonation and phrasing pauses.
fn phonemize_kokoro(text: &str, voice: &str) -> String {
    let mut out = String::new();
    let mut clause = String::new();
    for ch in text.chars() {
        if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '—' | '…') {
            let trimmed = clause.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push_str(&clause_to_kokoro_ipa(trimmed, voice));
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
        out.push_str(&clause_to_kokoro_ipa(trimmed, voice));
    }
    out
}

fn clause_to_kokoro_ipa(clause: &str, voice: &str) -> String {
    let output = Command::new("espeak-ng")
        .args(["--ipa", "-q", "-v", voice, "--", clause])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    if let Ok(out) = output
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        return normalize_espeak_for_kokoro(&raw);
    }
    // Lightweight rule-based English G2P fallback when espeak-ng is not installed.
    let s = clause
        .to_ascii_lowercase()
        .replace("tion", "ʃən")
        .replace("sion", "ʒən")
        .replace("ough", "oʊ")
        .replace("ight", "aɪt")
        .replace("ph", "f")
        .replace("sh", "ʃ")
        .replace("ch", "ʧ")
        .replace("th", "θ")
        .replace("ng", "ŋ")
        .replace("ck", "k")
        .replace("qu", "kw")
        .replace('g', "ɡ");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalizes `espeak-ng --ipa` output into Kokoro v1.0's Misaki-derived IPA vocabulary.
fn normalize_espeak_for_kokoro(raw: &str) -> String {
    let cleaned = raw
        .replace(['\u{200D}', '\u{0361}', '\u{035C}', '\n', '\r'], " ")
        // Affricates & common espeak-ng -> Kokoro vocab mappings.
        .replace("tʃ", "ʧ")
        .replace("dʒ", "ʤ")
        .replace("eɪ", "A")
        .replace("aɪ", "I")
        .replace("oʊ", "O")
        .replace("əʊ", "Q")
        .replace("ɔɪ", "Y")
        .replace("aʊ", "W")
        .replace("tɾ", "T")
        .replace('g', "ɡ")
        .replace('r', "ɹ");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses the `"vocab": { "<token>": <id>, ... }` map from HuggingFace `tokenizer.json`.
fn parse_kokoro_vocab(json: &str) -> Result<HashMap<char, i32>, String> {
    let pos = json
        .find("\"vocab\"")
        .ok_or_else(|| "Missing \"vocab\" in Kokoro tokenizer.json".to_string())?;
    let rest = &json[pos..];
    let brace = rest.find('{').ok_or_else(|| "Malformed Kokoro vocab".to_string())?;
    let body = &rest[brace + 1..];
    let end = body.find('}').ok_or_else(|| "Unterminated Kokoro vocab".to_string())?;
    let body = &body[..end];

    let mut map = HashMap::new();
    let mut i = 0;
    let bytes = body.as_bytes();
    while i < bytes.len() {
        let Some(q1) = body[i..].find('"') else { break };
        let key_start = i + q1 + 1;
        let (key_str, after_key) = parse_json_str(body, key_start)?;
        let Some(colon) = body[after_key..].find(':') else { break };
        let val_start = after_key + colon + 1;
        let rest_val = body[val_start..].trim_start();
        let num_end = rest_val
            .find(|c: char| !(c.is_ascii_digit() || c == '-'))
            .unwrap_or(rest_val.len());
        if let (Some(ch), Ok(id)) = (key_str.chars().next(), rest_val[..num_end].parse::<i32>()) {
            map.insert(ch, id);
        }
        i = val_start + (body[val_start..].len() - rest_val.len()) + num_end;
    }
    if map.is_empty() {
        return Err("Empty vocab in Kokoro tokenizer.json".into());
    }
    Ok(map)
}

fn parse_json_str(s: &str, start: usize) -> Result<(String, usize), String> {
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
    Err("Unterminated JSON string in Kokoro tokenizer.json".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kokoro_vocab_and_normalizes_ipa() {
        let json = r#"{"model":{"vocab":{"$":0," ":16,"\u0259":83,"\u0283":131,"a":43,"A":24}}}"#;
        let vocab = parse_kokoro_vocab(json).unwrap();
        assert_eq!(vocab.get(&'$'), Some(&0));
        assert_eq!(vocab.get(&' '), Some(&16));
        assert_eq!(vocab.get(&'ə'), Some(&83));
        assert_eq!(vocab.get(&'ʃ'), Some(&131));
        assert_eq!(normalize_espeak_for_kokoro("tʃeɪɡr"), "ʧAɡɹ");
    }

    #[test]
    #[ignore]
    fn live_kokoro_synthesis() {
        let dir = Path::new("/tmp/kokoro_test");
        let t0 = std::time::Instant::now();
        let tts = KokoroTts::load(dir, "af_heart").expect("load Kokoro-82M");
        let load_ms = t0.elapsed().as_millis();
        let t1 = std::time::Instant::now();
        let audio = tts
            .synthesize("Hello world. Sparse tensor algebra runs cleanly on modern hardware.", 1.0)
            .expect("synthesize");
        let synth_ms = t1.elapsed().as_millis();
        let secs = audio.samples.len() as f32 / audio.sample_rate as f32;
        eprintln!(
            "Kokoro-82M OK! load={}ms synth={}ms samples={} ({:.2}s @ {}Hz)",
            load_ms,
            synth_ms,
            audio.samples.len(),
            secs,
            audio.sample_rate
        );
        assert!(audio.samples.len() > 12_000, "expected real speech waveform");
    }
}
