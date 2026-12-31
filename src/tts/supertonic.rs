//! Pure-Rust Supertonic 2 neural TTS engine running on `rten 0.24`.
//!
//! Pipeline (4 ONNX models, 44.1 kHz studio audio, zero external phonemizer):
//! 1. Map normalized `<en>...</en>` Unicode code points through `unicode_indexer.json`.
//! 2. `duration_predictor.onnx`: predicts total speech duration in seconds (scaled by `1 / speed`).
//! 3. `text_encoder.onnx`: encodes text + speaker style `style_ttl`.
//! 4. `vector_estimator.onnx` (5-step flow matching): denoises Gaussian latents into acoustic latents.
//! 5. `vocoder.onnx`: decodes latents into a 44.1 kHz mono waveform.

use std::path::{Path, PathBuf};

use rten::{Model, Value, ValueOrView};
use rten_tensor::{AsView, NdTensor};

use super::SynthesizedAudio;

pub const SAMPLE_RATE: u32 = 44_100;
const BASE_CHUNK_SIZE: usize = 512;
const CHUNK_COMPRESS_FACTOR: usize = 6;
const LATENT_DIM: usize = 24;
const DENOISE_STEPS: usize = 5;

struct SpeakerStyle {
    name: String,
    ttl_dims: [usize; 3],
    ttl_data: Vec<f32>,
    dp_dims: [usize; 3],
    dp_data: Vec<f32>,
}

pub struct SupertonicTts {
    base_dir: PathBuf,
    indexer: Vec<i32>,
    dp: Model,
    text_enc: Model,
    vector_est: Model,
    vocoder: Model,
    style: SpeakerStyle,
    rng_state: u64,
}

impl SupertonicTts {
    pub fn load(voices_dir: &Path, speaker: &str) -> Result<Self, String> {
        let base_dir = voices_dir.join("supertonic-2");
        let indexer_text = std::fs::read_to_string(base_dir.join("unicode_indexer.json"))
            .map_err(|e| format!("Could not read unicode_indexer.json: {e}"))?;
        let indexer = parse_i32_array(&indexer_text)?;

        let load_m = |file: &str| -> Result<Model, String> {
            let p = base_dir.join(file);
            Model::load_file(&p).map_err(|e| format!("Could not load {}: {e}", p.display()))
        };
        let dp = load_m("duration_predictor.onnx")?;
        let text_enc = load_m("text_encoder.onnx")?;
        let vector_est = load_m("vector_estimator.onnx")?;
        let vocoder = load_m("vocoder.onnx")?;

        let speaker_id = if speaker.is_empty() { "F1" } else { speaker };
        let style = load_speaker_style(&base_dir, speaker_id)?;

        Ok(SupertonicTts {
            base_dir,
            indexer,
            dp,
            text_enc,
            vector_est,
            vocoder,
            style,
            rng_state: 0x9E37_79B9_7F4A_7C15,
        })
    }

    /// Switches speaker style (`"F1"`..`"F5"`, `"M1"`..`"M5"`) without reloading ONNX weights.
    pub fn set_speaker(&mut self, speaker: &str) -> Result<(), String> {
        if self.style.name == speaker {
            return Ok(());
        }
        self.style = load_speaker_style(&self.base_dir, speaker)?;
        Ok(())
    }

    pub fn synthesize(&mut self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        let speed = speed.clamp(0.5, 2.2);
        let preprocessed = preprocess_supertonic_text(text, "en");
        let mut ids: Vec<i32> = Vec::with_capacity(preprocessed.len());
        for ch in preprocessed.chars() {
            let cp = ch as usize;
            let mapped = self.indexer.get(cp).copied().unwrap_or(-1);
            if mapped >= 0 {
                ids.push(mapped);
            }
        }
        if ids.is_empty() {
            return Ok(SynthesizedAudio { sample_rate: SAMPLE_RATE, samples: Vec::new() });
        }

        let seq_len = ids.len();
        let text_ids = NdTensor::from_data([1, seq_len], ids);
        let text_mask = NdTensor::from_data([1, 1, seq_len], vec![1.0f32; seq_len]);
        let style_dp = NdTensor::from_data(self.style.dp_dims, self.style.dp_data.clone());
        let style_ttl = NdTensor::from_data(self.style.ttl_dims, self.style.ttl_data.clone());

        // 1. Duration prediction.
        let dp_in = vec![
            (self.dp.node_id("text_ids").map_err(|e| format!("dp text_ids: {e}"))?, ValueOrView::View(text_ids.view().into())),
            (self.dp.node_id("style_dp").map_err(|e| format!("dp style_dp: {e}"))?, ValueOrView::View(style_dp.view().into())),
            (self.dp.node_id("text_mask").map_err(|e| format!("dp text_mask: {e}"))?, ValueOrView::View(text_mask.view().into())),
        ];
        let dp_out_id = self.dp.node_id("duration").map_err(|e| format!("dp duration: {e}"))?;
        let dp_out = self.dp.run(dp_in, &[dp_out_id], None).map_err(|e| format!("Supertonic duration failed: {e}"))?;
        let dur_tensor: NdTensor<f32, 1> = dp_out[0].clone().try_into().map_err(|e| format!("dp output shape: {e:?}"))?;
        let raw_dur = dur_tensor[[0]].max(0.15);
        let dur_secs = (raw_dur / speed).clamp(0.15, 30.0);

        // 2. Text encoder.
        let te_in = vec![
            (self.text_enc.node_id("text_ids").map_err(|e| format!("te text_ids: {e}"))?, ValueOrView::View(text_ids.view().into())),
            (self.text_enc.node_id("style_ttl").map_err(|e| format!("te style_ttl: {e}"))?, ValueOrView::View(style_ttl.view().into())),
            (self.text_enc.node_id("text_mask").map_err(|e| format!("te text_mask: {e}"))?, ValueOrView::View(text_mask.view().into())),
        ];
        let te_out_id = self.text_enc.node_id("text_emb").map_err(|e| format!("te text_emb: {e}"))?;
        let te_out = self
            .text_enc
            .run(te_in, &[te_out_id], None)
            .map_err(|e| format!("Supertonic text encoder failed: {e}"))?;
        let text_emb: NdTensor<f32, 3> = te_out[0].clone().try_into().map_err(|e| format!("te output shape: {e:?}"))?;

        // 3. Sample Gaussian noisy latent and run 5-step flow matching.
        let wav_len = (dur_secs * SAMPLE_RATE as f32).round() as usize;
        let chunk_size = BASE_CHUNK_SIZE * CHUNK_COMPRESS_FACTOR;
        let latent_len = wav_len.div_ceil(chunk_size).max(1);
        let latent_ch = LATENT_DIM * CHUNK_COMPRESS_FACTOR;

        let mut xt_data = Vec::with_capacity(latent_ch * latent_len);
        for _ in 0..(latent_ch * latent_len) {
            xt_data.push(self.next_normal());
        }
        let mut xt = NdTensor::from_data([1, latent_ch, latent_len], xt_data);
        let latent_mask = NdTensor::from_data([1, 1, latent_len], vec![1.0f32; latent_len]);
        let total_step = NdTensor::from_data([1], vec![DENOISE_STEPS as f32]);

        let id_noisy = self.vector_est.node_id("noisy_latent").map_err(|e| format!("ve noisy_latent: {e}"))?;
        let id_text_emb = self.vector_est.node_id("text_emb").map_err(|e| format!("ve text_emb: {e}"))?;
        let id_style = self.vector_est.node_id("style_ttl").map_err(|e| format!("ve style_ttl: {e}"))?;
        let id_lmask = self.vector_est.node_id("latent_mask").map_err(|e| format!("ve latent_mask: {e}"))?;
        let id_tmask = self.vector_est.node_id("text_mask").map_err(|e| format!("ve text_mask: {e}"))?;
        let id_step = self.vector_est.node_id("current_step").map_err(|e| format!("ve current_step: {e}"))?;
        let id_total = self.vector_est.node_id("total_step").map_err(|e| format!("ve total_step: {e}"))?;
        let id_out = self.vector_est.node_id("denoised_latent").map_err(|e| format!("ve denoised_latent: {e}"))?;

        for step in 0..DENOISE_STEPS {
            let cur_step = NdTensor::from_data([1], vec![step as f32]);
            let ve_in = vec![
                (id_noisy, ValueOrView::View(xt.view().into())),
                (id_text_emb, ValueOrView::View(text_emb.view().into())),
                (id_style, ValueOrView::View(style_ttl.view().into())),
                (id_lmask, ValueOrView::View(latent_mask.view().into())),
                (id_tmask, ValueOrView::View(text_mask.view().into())),
                (id_step, ValueOrView::View(cur_step.view().into())),
                (id_total, ValueOrView::View(total_step.view().into())),
            ];
            let ve_out = self
                .vector_est
                .run(ve_in, &[id_out], None)
                .map_err(|e| format!("Supertonic denoiser step {step} failed: {e}"))?;
            xt = ve_out[0].clone().try_into().map_err(|e| format!("ve output shape: {e:?}"))?;
        }

        // 4. Vocoder -> 44.1 kHz waveform.
        let voc_in_id = self.vocoder.node_id("latent").map_err(|e| format!("voc latent: {e}"))?;
        let voc_out_id = self.vocoder.node_id("wav_tts").map_err(|e| format!("voc wav_tts: {e}"))?;
        let voc_out = self
            .vocoder
            .run(vec![(voc_in_id, ValueOrView::View(xt.view().into()))], &[voc_out_id], None)
            .map_err(|e| format!("Supertonic vocoder failed: {e}"))?;
        let wav_f32: Vec<f32> = match &voc_out[0] {
            Value::FloatTensor(t) => t.iter().copied().collect(),
            other => return Err(format!("Unexpected vocoder output type: {other:?}")),
        };
        let keep = wav_len.min(wav_f32.len());
        let slice = &wav_f32[..keep];
        // Gentle automatic gain so studio output plays at a comfortable listening level without clipping.
        let peak = slice.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        let gain = if peak > 1e-4 { (0.72 / peak).min(2.2) } else { 1.0 };
        let samples: Vec<i16> = slice
            .iter()
            .map(|&s| ((s * gain).clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect();

        Ok(SynthesizedAudio { sample_rate: SAMPLE_RATE, samples })
    }

    /// Standard normal `N(0, 1)` sample using xorshift64* + Box-Muller transform.
    fn next_normal(&mut self) -> f32 {
        let u1 = self.next_uniform().max(1e-7);
        let u2 = self.next_uniform();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }

    fn next_uniform(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        let bits = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40;
        (bits as f32) / ((1u32 << 24) as f32)
    }
}

fn preprocess_supertonic_text(text: &str, lang: &str) -> String {
    let mut cleaned = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        // Strip emoji/pictograph blocks that Supertonic strips during preprocessing.
        let cp = ch as u32;
        if (0x1F300..=0x1FAFF).contains(&cp) || (0x2600..=0x27BF).contains(&cp) {
            continue;
        }
        match ch {
            '–' | '‑' | '—' => cleaned.push('-'),
            '_' => cleaned.push(' '),
            '“' | '”' => cleaned.push('"'),
            '‘' | '’' => cleaned.push('\''),
            '\n' | '\r' | '\t' => cleaned.push(' '),
            c => cleaned.push(c),
        }
    }
    let mut collapsed = String::with_capacity(cleaned.len());
    let mut prev_space = true;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    let mut s = collapsed.trim().to_string();
    if !s.is_empty() && !matches!(s.chars().last(), Some('.' | '!' | '?' | ';' | ':' | ',' | '"' | '\'' | ')')) {
        s.push('.');
    }
    format!("<{lang}>{s}</{lang}>")
}

fn load_speaker_style(base_dir: &Path, speaker: &str) -> Result<SpeakerStyle, String> {
    let path = base_dir.join("voice_styles").join(format!("{speaker}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("Could not read voice style {}: {e}", path.display()))?;
    let (ttl_dims, ttl_data) = parse_style_component(&text, "\"style_ttl\"")?;
    let (dp_dims, dp_data) = parse_style_component(&text, "\"style_dp\"")?;
    Ok(SpeakerStyle { name: speaker.to_string(), ttl_dims, ttl_data, dp_dims, dp_data })
}

fn parse_style_component(json: &str, key: &str) -> Result<([usize; 3], Vec<f32>), String> {
    let start = json.find(key).ok_or_else(|| format!("Missing {key} in voice style JSON"))?;
    let slice = &json[start..];
    let data_pos = slice.find("\"data\"").ok_or_else(|| format!("Missing data in {key}"))?;
    let dims_pos = slice.find("\"dims\"").ok_or_else(|| format!("Missing dims in {key}"))?;
    let data_slice = &slice[data_pos..dims_pos];
    let data = parse_f32_numbers(data_slice);
    let dims_slice = &slice[dims_pos..];
    let dims_end = dims_slice.find(']').ok_or_else(|| format!("Malformed dims in {key}"))?;
    let dims_vec = parse_usize_numbers(&dims_slice[..=dims_end]);
    if dims_vec.len() != 3 {
        return Err(format!("Expected 3 dims for {key}, got {:?}", dims_vec));
    }
    let dims = [dims_vec[0], dims_vec[1], dims_vec[2]];
    let expected = dims[0] * dims[1] * dims[2];
    if data.len() != expected {
        return Err(format!("Expected {expected} floats for {key}, got {}", data.len()));
    }
    Ok((dims, data))
}

fn parse_i32_array(json: &str) -> Result<Vec<i32>, String> {
    let mut out = Vec::with_capacity(65_536);
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if let Ok(v) = json[start..i].parse::<i32>() {
                out.push(v);
            }
        } else {
            i += 1;
        }
    }
    if out.is_empty() {
        return Err("Empty unicode_indexer.json".into());
    }
    Ok(out)
}

fn parse_f32_numbers(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            if let Ok(v) = s[start..i].parse::<f32>() {
                out.push(v);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn parse_usize_numbers(s: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if let Ok(v) = s[start..i].parse::<usize>() {
                out.push(v);
            }
        } else {
            i += 1;
        }
    }
    out
}
