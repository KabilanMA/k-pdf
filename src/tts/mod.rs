//! Pure-Rust neural text-to-speech (`rten 0.24`) + auto-managed local runtime
//! for Read Aloud.
//!
//! Built-in pure-Rust CPU ONNX backends (zero C++ ML runtimes):
//! - **Supertonic 2** (`44.1 kHz`, 10 expressive voices, 5 languages, no external phonemizer)
//! - **Kokoro-82M v1.0** (`24 kHz`, 8 curated US/UK voices, top-tier audiobook cadence)
//! - **Piper VITS** (`22.05 kHz`, compact ~63 MB per voice)
//!
//! Auto-managed local Python/GPU/CPU models (isolated venv + auto-start/stop):
//! - **Chatterbox** (Resemble AI)
//! - **Orpheus 3B** (Canopy Labs)
//! - **F5-TTS** (Diffusion flow-matching)
//! - **Sesame CSM-1B** (Conversational Speech Model)

pub mod catalog;
pub mod espeak;
pub mod hardware;
mod kokoro;
pub mod llm;
pub mod managed;
mod piper;
pub mod remote;
mod supertonic;

use std::path::Path;
use std::sync::atomic::AtomicBool;

pub use catalog::{
    CSM_SPEAKERS, HardwareReq, KOKORO_SPEAKERS, ORPHEUS_SPEAKERS, SUPERTONIC_SPEAKERS, SpeakerOption,
    TtsSettings, VOICE_MODELS, VoiceBackend, VoiceFile, VoiceModelId, VoiceModelSpec,
    find_active_voice_model, find_voice_model, user_voices_dir, verify_file_sha256, voice_dirs_with,
};
pub use espeak::{
    ESPEAK_WIN_MSI_BYTES, find_espeak_ng, hide_console_window, install_espeak_ng_windows,
    run_espeak_ipa, silent_command,
};
pub use hardware::{Compatibility, CompatibilityStatus, GpuInfo, HardwareReport};
pub use llm::{
    LLM_MODELS, LlmInstallProgress, LlmModelId, LlmModelSpec, LlmRewriter, MathSpeechEngine,
    evaluate_llm_hardware, find_llama_server, find_llm_model, install_hybrid_llm, is_hybrid_ready,
    llama_cpp_dir, llm_dir, llm_model_path, remove_llm_model,
};
pub use managed::{
    ManagedServer, SetupProgress, find_managed_runtime, is_runtime_installed, remove_runtime, runtime_dir,
    setup_runtime,
};
pub use remote::probe_server;

/// Mono 16-bit PCM audio produced by a neural TTS engine.
#[derive(Clone, Debug)]
pub struct SynthesizedAudio {
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

/// Loaded neural TTS engine ready to synthesize sentences.
pub enum TtsEngine {
    Supertonic(Box<supertonic::SupertonicTts>),
    Kokoro(Box<kokoro::KokoroTts>),
    Piper(Box<piper::PiperTts>),
    Remote {
        client: Box<remote::RemoteTts>,
        /// Auto-launched local child server (terminated automatically on Drop).
        _managed: Option<ManagedServer>,
    },
}

impl TtsEngine {
    /// Loads a native CPU ONNX engine from `voices_dir` (or auto-starts/connects
    /// a managed local-server model).
    pub fn load(voices_dir: &Path, id: VoiceModelId, speaker: &str) -> Result<Self, String> {
        let never_stop = AtomicBool::new(false);
        Self::load_with_endpoint(voices_dir, id, speaker, None, &never_stop)
    }

    /// Loads `id`. For [`VoiceBackend::LocalServer`] models:
    /// 1. If a server is already responding at `endpoint`, connects to it directly.
    /// 2. Otherwise, if `endpoint` is on localhost and an auto-managed runtime is
    ///    installed in `voices_dir`, spawns it automatically and waits until ready.
    pub fn load_with_endpoint(
        voices_dir: &Path,
        id: VoiceModelId,
        speaker: &str,
        endpoint_override: Option<&str>,
        stop: &AtomicBool,
    ) -> Result<Self, String> {
        match id {
            VoiceModelId::Supertonic2 => Ok(TtsEngine::Supertonic(Box::new(
                supertonic::SupertonicTts::load(voices_dir, speaker)?,
            ))),
            VoiceModelId::Kokoro82m => Ok(TtsEngine::Kokoro(Box::new(
                kokoro::KokoroTts::load(voices_dir, speaker)?,
            ))),
            VoiceModelId::PiperLessac | VoiceModelId::PiperRyan | VoiceModelId::PiperCori => {
                Ok(TtsEngine::Piper(Box::new(piper::PiperTts::load(voices_dir, id)?)))
            }
            VoiceModelId::Chatterbox
            | VoiceModelId::Orpheus3b
            | VoiceModelId::F5Tts
            | VoiceModelId::SesameCsm => {
                let VoiceBackend::LocalServer {
                    default_endpoint,
                    api_model,
                    default_voice,
                } = id.spec().backend
                else {
                    unreachable!();
                };
                let ep = endpoint_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_endpoint);
                let voice = if speaker.trim().is_empty() {
                    default_voice
                } else {
                    speaker.trim()
                };

                // If nothing is already listening at `ep`, auto-launch our managed
                // local runtime so users never have to run a server manually.
                let mut managed_srv = None;
                let effective_ep = if probe_server(ep).is_ok() {
                    ep.to_string()
                } else if managed::is_localhost_endpoint(ep) {
                    let rt_base = if !voices_dir.as_os_str().is_empty() && is_runtime_installed(voices_dir, id) {
                        Some(voices_dir.to_path_buf())
                    } else {
                        find_managed_runtime(id, None)
                    };
                    if let Some(base) = rt_base {
                        let port = managed::endpoint_port(id, ep);
                        let srv = ManagedServer::spawn_and_wait(&base, id, port, stop)?;
                        let ep_out = srv.endpoint.clone();
                        managed_srv = Some(srv);
                        ep_out
                    } else {
                        return Err(format!(
                            "{} is not installed yet. Open Read Aloud voices and click \"Auto-install & set up\" (or run `k-pdf-cli voices setup {}`).",
                            id.spec().name,
                            id.id()
                        ));
                    }
                } else {
                    ep.to_string()
                };

                let client = remote::RemoteTts::new(&effective_ep, api_model, voice)?;
                Ok(TtsEngine::Remote {
                    client: Box::new(client),
                    _managed: managed_srv,
                })
            }
        }
    }

    pub fn set_speaker(&mut self, speaker: &str) -> Result<(), String> {
        match self {
            TtsEngine::Supertonic(st) => st.set_speaker(speaker),
            TtsEngine::Kokoro(k) => k.set_speaker(speaker),
            TtsEngine::Piper(_) => Ok(()),
            TtsEngine::Remote { client, .. } => {
                client.set_speaker(speaker);
                Ok(())
            }
        }
    }

    pub fn synthesize(&mut self, text: &str, speed: f32) -> Result<SynthesizedAudio, String> {
        // Safety net: ensure raw Unicode Mathematical Alphanumeric codepoints
        // (e.g. `𝐴` U+1D434) never reach espeak-ng / TTS engines as "letter 1 D 4 34".
        let safe = crate::read_math::normalize_math_unicode(text);
        match self {
            TtsEngine::Supertonic(st) => st.synthesize(&safe, speed),
            TtsEngine::Kokoro(k) => k.synthesize(&safe, speed),
            TtsEngine::Piper(p) => p.synthesize(&safe, speed),
            TtsEngine::Remote { client, .. } => client.synthesize(&safe, speed),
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
