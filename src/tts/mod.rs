//! Pure-Rust neural text-to-speech (`rten 0.24`) for Read Aloud.
//!
//! Supports two neural ONNX backends out of the box with zero C++ ML runtimes:
//! - **Supertonic 2** (`44.1 kHz`, 10 expressive voices, 5 languages, no external phonemizer)
//! - **Piper VITS** (`22.05 kHz`, compact ~60 MB per voice)

pub mod catalog;
mod piper;
mod supertonic;

use std::path::Path;

pub use catalog::{
    SUPERTONIC_SPEAKERS, SpeakerOption, TtsSettings, VOICE_MODELS, VoiceFile, VoiceModelId, VoiceModelSpec,
    find_active_voice_model, find_voice_model, user_voices_dir, verify_file_sha256, voice_dirs_with,
};

/// Mono 16-bit PCM audio produced by a neural TTS engine.
#[derive(Clone, Debug)]
pub struct SynthesizedAudio {
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

/// Loaded neural TTS engine ready to synthesize sentences.
pub enum TtsEngine {
    Supertonic(Box<supertonic::SupertonicTts>),
    Piper(Box<piper::PiperTts>),
}

impl TtsEngine {
    pub fn load(voices_dir: &Path, id: VoiceModelId, speaker: &str) -> Result<Self, String> {
        match id {
            VoiceModelId::Supertonic2 => Ok(TtsEngine::Supertonic(Box::new(supertonic::SupertonicTts::load(
                voices_dir, speaker,
            )?))),
            VoiceModelId::PiperLessac | VoiceModelId::PiperRyan | VoiceModelId::PiperCori => {
                Ok(TtsEngine::Piper(Box::new(piper::PiperTts::load(voices_dir, id)?)))
            }
        }
    }

    pub fn set_speaker(&mut self, speaker: &str) -> Result<(), String> {
        match self {
            TtsEngine::Supertonic(st) => st.set_speaker(speaker),
            TtsEngine::Piper(_) => Ok(()),
        }
    }

    pub fn synthesize(&mut self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        match self {
            TtsEngine::Supertonic(st) => st.synthesize(text, speed),
            TtsEngine::Piper(p) => p.synthesize(text, speed),
        }
    }
}

/// Encodes mono 16-bit PCM samples as a standard RIFF WAVE file.
pub fn encode_wav(audio: &SynthesizedAudio) -> Vec<u8> {
    let data_bytes = (audio.samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&audio.sample_rate.to_le_bytes());
    out.extend_from_slice(&(audio.sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in &audio.samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_matches_pcm_length() {
        let wav = encode_wav(&SynthesizedAudio { sample_rate: 22_050, samples: vec![0, 1000, -1000] });
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 6);
    }
}
