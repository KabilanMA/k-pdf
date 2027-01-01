//! Catalog of Read Aloud neural voice models (both built-in pure-Rust CPU ONNX
//! models and GPU-class local-server models), hardware requirements, user
//! guidance, persistent viewer settings, folder lookup, and SHA-256 verification.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::read::ReadMode;

use super::llm::{LlmModelId, MathSpeechEngine};

/// How a voice model runs on the user's machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceBackend {
    /// Runs directly inside `k-pdf` on CPU via pure-Rust `rten` (one-click
    /// SHA-256 verified download, zero Python or external server needed).
    NativeCpu,
    /// Heavy GPU-class LLM/diffusion TTS model run in a local OpenAI-compatible
    /// `/v1/audio/speech` server (CUDA / ROCm / Apple Silicon Metal).
    LocalServer {
        default_endpoint: &'static str,
        api_model: &'static str,
        default_voice: &'static str,
    },
}

/// Hardware requirements used by [`super::hardware::HardwareReport::evaluate`]
/// to tell users whether a model will run smoothly on their machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareReq {
    pub min_ram_gb: u32,
    pub rec_ram_gb: u32,
    pub min_vram_gb: u32,
    pub rec_vram_gb: u32,
    /// Minimum CPU threads for CPU-only fallback mode (0 = CPU fallback not viable).
    pub min_cpu_cores: usize,
    /// Minimum system RAM (GB) for CPU-only fallback mode.
    pub min_cpu_ram_gb: u32,
    /// Human-readable expected latency when running in CPU mode.
    pub cpu_speed_note: &'static str,
    /// Approximate total disk footprint in MiB (model weights + isolated venv if applicable).
    pub disk_mb: u64,
    pub summary: &'static str,
}

/// Which neural TTS voice model to use for Read Aloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VoiceModelId {
    /// Supertone Supertonic 2: expressive 44.1 kHz studio speech with 10
    /// speakers (5 female, 5 male), 5 languages, zero external phonemizer.
    #[default]
    Supertonic2,
    /// Kokoro-82M v1.0: top-tier 24 kHz audiobook cadence with 8 built-in
    /// American & British voices, running natively in pure Rust (`rten`).
    Kokoro82m,
    /// Piper VITS (`en_US-lessac-medium`): compact 60 MB US English female voice.
    PiperLessac,
    /// Piper VITS (`en_US-ryan-medium`): compact 60 MB US English male voice.
    PiperRyan,
    /// Piper VITS (`en_GB-cori-medium`): compact 60 MB British English female voice.
    PiperCori,
    /// Resemble AI Chatterbox (350M Turbo / 500M Multilingual, GPU local server).
    Chatterbox,
    /// Canopy Labs Orpheus 3B (Llama-3 Speech-LLM + SNAC, GPU local server).
    Orpheus3b,
    /// F5-TTS (335M Flow-Matching Diffusion Transformer + Vocos, GPU local server).
    F5Tts,
    /// Sesame CSM-1B (1.6B Conversational Speech Model + Mimi, GPU local server).
    SesameCsm,
}

impl VoiceModelId {
    pub const ALL: [VoiceModelId; 9] = [
        VoiceModelId::Supertonic2,
        VoiceModelId::Kokoro82m,
        VoiceModelId::PiperLessac,
        VoiceModelId::PiperRyan,
        VoiceModelId::PiperCori,
        VoiceModelId::Chatterbox,
        VoiceModelId::Orpheus3b,
        VoiceModelId::F5Tts,
        VoiceModelId::SesameCsm,
    ];

    pub fn id(self) -> &'static str {
        match self {
            VoiceModelId::Supertonic2 => "supertonic-2",
            VoiceModelId::Kokoro82m => "kokoro-82m",
            VoiceModelId::PiperLessac => "piper-lessac",
            VoiceModelId::PiperRyan => "piper-ryan",
            VoiceModelId::PiperCori => "piper-cori",
            VoiceModelId::Chatterbox => "chatterbox",
            VoiceModelId::Orpheus3b => "orpheus-3b",
            VoiceModelId::F5Tts => "f5-tts",
            VoiceModelId::SesameCsm => "csm-1b",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "supertonic-2" | "supertonic" | "supertonic2" => Some(VoiceModelId::Supertonic2),
            "kokoro-82m" | "kokoro" | "kokoro82m" => Some(VoiceModelId::Kokoro82m),
            "piper-lessac" | "lessac" => Some(VoiceModelId::PiperLessac),
            "piper-ryan" | "ryan" => Some(VoiceModelId::PiperRyan),
            "piper-cori" | "cori" => Some(VoiceModelId::PiperCori),
            "chatterbox" | "chatterbox-tts" => Some(VoiceModelId::Chatterbox),
            "orpheus-3b" | "orpheus" | "orpheus3b" => Some(VoiceModelId::Orpheus3b),
            "f5-tts" | "f5tts" | "f5" => Some(VoiceModelId::F5Tts),
            "csm-1b" | "csm" | "sesame-csm" | "sesame" => Some(VoiceModelId::SesameCsm),
            _ => None,
        }
    }

    pub fn spec(self) -> &'static VoiceModelSpec {
        VOICE_MODELS.iter().find(|m| m.id == self).unwrap()
    }

    pub fn is_local_server(self) -> bool {
        matches!(self.spec().backend, VoiceBackend::LocalServer { .. })
    }

    /// Available speaker presets for this model (empty for single-speaker models).
    pub fn speakers(self) -> &'static [SpeakerOption] {
        match self {
            VoiceModelId::Supertonic2 => SUPERTONIC_SPEAKERS,
            VoiceModelId::Kokoro82m => KOKORO_SPEAKERS,
            VoiceModelId::Orpheus3b => ORPHEUS_SPEAKERS,
            VoiceModelId::SesameCsm => CSM_SPEAKERS,
            _ => &[],
        }
    }

    /// Default speaker ID for this model.
    pub fn default_speaker(self) -> &'static str {
        if let Some(first) = self.speakers().first() {
            first.id
        } else if let VoiceBackend::LocalServer { default_voice, .. } = self.spec().backend {
            default_voice
        } else {
            ""
        }
    }
}

/// One downloadable file belonging to a native CPU voice model.
#[derive(Clone, Copy, Debug)]
pub struct VoiceFile {
    /// Relative path inside the voices directory (e.g. `kokoro-82m/model.onnx`).
    pub name: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// Built-in speaker style option for multi-speaker models.
#[derive(Clone, Copy, Debug)]
pub struct SpeakerOption {
    pub id: &'static str,
    pub label: &'static str,
}

pub const SUPERTONIC_SPEAKERS: &[SpeakerOption] = &[
    SpeakerOption { id: "F1", label: "F1 — Calm Female" },
    SpeakerOption { id: "F2", label: "F2 — Warm Female" },
    SpeakerOption { id: "F3", label: "F3 — Bright Female" },
    SpeakerOption { id: "F4", label: "F4 — Clear Female" },
    SpeakerOption { id: "F5", label: "F5 — Expressive Female" },
    SpeakerOption { id: "M1", label: "M1 — Clear Male" },
    SpeakerOption { id: "M2", label: "M2 — Warm Male" },
    SpeakerOption { id: "M3", label: "M3 — Deep Male" },
    SpeakerOption { id: "M4", label: "M4 — Crisp Male" },
    SpeakerOption { id: "M5", label: "M5 — Expressive Male" },
];

pub const KOKORO_SPEAKERS: &[SpeakerOption] = &[
    SpeakerOption { id: "af_heart", label: "Heart — Warm US Female (Top Rated)" },
    SpeakerOption { id: "af_bella", label: "Bella — Expressive US Female" },
    SpeakerOption { id: "af_nicole", label: "Nicole — Calm US Female" },
    SpeakerOption { id: "af_sarah", label: "Sarah — Clear US Female" },
    SpeakerOption { id: "am_michael", label: "Michael — Clear US Male" },
    SpeakerOption { id: "am_adam", label: "Adam — Deep US Male" },
    SpeakerOption { id: "bf_emma", label: "Emma — Crisp UK Female" },
    SpeakerOption { id: "bm_george", label: "George — Warm UK Male" },
];

pub const ORPHEUS_SPEAKERS: &[SpeakerOption] = &[
    SpeakerOption { id: "tara", label: "Tara — Expressive Female (Default)" },
    SpeakerOption { id: "leah", label: "Leah — Warm Female" },
    SpeakerOption { id: "jess", label: "Jess — Bright Female" },
    SpeakerOption { id: "mia", label: "Mia — Calm Female" },
    SpeakerOption { id: "zoe", label: "Zoe — Clear Female" },
    SpeakerOption { id: "leo", label: "Leo — Natural Male" },
    SpeakerOption { id: "dan", label: "Dan — Deep Male" },
    SpeakerOption { id: "zac", label: "Zac — Crisp Male" },
];

pub const CSM_SPEAKERS: &[SpeakerOption] = &[
    SpeakerOption { id: "0", label: "Speaker 0 — Conversational (Default)" },
    SpeakerOption { id: "1", label: "Speaker 1 — Alternate Conversational" },
];

/// Full metadata, hardware requirements, and user setup instructions shown in
/// the Read Aloud Voices dialog and CLI.
#[derive(Clone, Copy, Debug)]
pub struct VoiceModelSpec {
    pub id: VoiceModelId,
    pub name: &'static str,
    pub backend: VoiceBackend,
    pub summary: &'static str,
    /// Plain-English explanation of what the user is downloading/running and its trade-offs.
    pub what_to_know: &'static str,
    /// Step-by-step setup & usage instructions shown in the UI and CLI.
    pub setup_instructions: &'static str,
    pub languages: &'static str,
    pub quality: &'static str,
    pub architecture: &'static str,
    pub license: &'static str,
    pub source: &'static str,
    pub hardware: HardwareReq,
    /// Whether installing `espeak-ng` noticeably improves pronunciation.
    pub benefits_from_espeak: bool,
    pub files: &'static [VoiceFile],
}

impl VoiceModelSpec {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    pub fn is_present_in(&self, dir: &Path) -> bool {
        !self.files.is_empty() && self.files.iter().all(|f| dir.join(f.name).is_file())
    }
}

const SUPERTONIC_2_FILES: &[VoiceFile] = &[
    VoiceFile {
        name: "supertonic-2/duration_predictor.onnx",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/duration_predictor.onnx",
        bytes: 1_521_526,
        sha256: "6d556b3691165c364be91dc0bd894656b5949f5acd2750d8ec2f954010845011",
    },
    VoiceFile {
        name: "supertonic-2/text_encoder.onnx",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/text_encoder.onnx",
        bytes: 27_431_318,
        sha256: "dd5f535ed629f7df86071043e15f541ce1b2ab7f1bdbce4c7892b307bca79fa3",
    },
    VoiceFile {
        name: "supertonic-2/vector_estimator.onnx",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/vector_estimator.onnx",
        bytes: 132_471_364,
        sha256: "105e9d66fd8756876b210a6b4aa03fc393b1eaca3a8dadcc8d9a3bc785c86a35",
    },
    VoiceFile {
        name: "supertonic-2/vocoder.onnx",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/vocoder.onnx",
        bytes: 101_405_066,
        sha256: "19bd51f47a186069c752403518a40f7ea4c647455056d2511f7249691ecddf7c",
    },
    VoiceFile {
        name: "supertonic-2/tts.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/tts.json",
        bytes: 8_699,
        sha256: "ee531d9af9b80438a2ed703e22155ee6c83b12595ab22fd3bb6de94c7502fe96",
    },
    VoiceFile {
        name: "supertonic-2/unicode_indexer.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/onnx/unicode_indexer.json",
        bytes: 262_196,
        sha256: "b7662a73a0703f43b97c0f2e089f8e8325e26f5d841aca393b5a54c509c92df1",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/F1.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/F1.json",
        bytes: 420_050,
        sha256: "6106950ebeb8a5da29ea22075f605db659cd07dbc288a68292543d9129aa250f",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/F2.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/F2.json",
        bytes: 420_293,
        sha256: "8b97feb16d79ac0447136796708feac5f83dbabe92a5be1168212653c38729ae",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/F3.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/F3.json",
        bytes: 419_887,
        sha256: "7eda5bccb4e6eb7f228fa182462d5fcf982d77628234603599027f0734d70c29",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/F4.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/F4.json",
        bytes: 419_642,
        sha256: "e056fc2bee393edc8bff761eb28f33fb461e8dad828c3b05348a010ac1b7bb79",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/F5.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/F5.json",
        bytes: 419_709,
        sha256: "ce7645ad7e3c13cca04e0d62bf890ef9ac401988005ba8f5e9c9b59257bc6931",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/M1.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/M1.json",
        bytes: 420_510,
        sha256: "a04c823cbda6dd1c7de131ec68fea83bbb70d7f29d61623304eb871e3b83b5a1",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/M2.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/M2.json",
        bytes: 420_285,
        sha256: "7ddd07bf873a3fd67d09ef4e8293b486beb658158b47e371166198e4c6926072",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/M3.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/M3.json",
        bytes: 420_005,
        sha256: "e8e77a56459e4dc8cdfeb88e6f778dc9a0adf22e1184414f4b0e82a5d1edbe72",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/M4.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/M4.json",
        bytes: 419_957,
        sha256: "95322725e4d25d9ed4e7dcccbf0f3726b0e9a2471d876b7942373218dbd30174",
    },
    VoiceFile {
        name: "supertonic-2/voice_styles/M5.json",
        url: "https://huggingface.co/Supertone/supertonic-2/resolve/main/voice_styles/M5.json",
        bytes: 419_619,
        sha256: "be52f82327da63ff18481ce2dd8060c7df432e0168d748745ef3e21b92d706a5",
    },
];

const KOKORO_82M_FILES: &[VoiceFile] = &[
    VoiceFile {
        name: "kokoro-82m/model.onnx",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/onnx/model.onnx",
        bytes: 325_532_232,
        sha256: "8fbea51ea711f2af382e88c833d9e288c6dc82ce5e98421ea61c058ce21a34cb",
    },
    VoiceFile {
        name: "kokoro-82m/tokenizer.json",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/tokenizer.json",
        bytes: 3_497,
        sha256: "77a02c8e164413299b4b4c403b14f8e0e1c1b727db4d46a09d6327b861060a34",
    },
    VoiceFile {
        name: "kokoro-82m/voices/af_heart.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/af_heart.bin",
        bytes: 522_240,
        sha256: "d583ccff3cdca2f7fae535cb998ac07e9fcb90f09737b9a41fa2734ec44a8f0b",
    },
    VoiceFile {
        name: "kokoro-82m/voices/af_bella.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/af_bella.bin",
        bytes: 522_240,
        sha256: "f69d836209b78eb8c66e75e3cda491e26ea838a3674257e9d4e5703cbaf55c8b",
    },
    VoiceFile {
        name: "kokoro-82m/voices/af_nicole.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/af_nicole.bin",
        bytes: 522_240,
        sha256: "cd2191ab31b914ed7b318416b0e4440fdf392ddad9106a060819aa600a64f59a",
    },
    VoiceFile {
        name: "kokoro-82m/voices/af_sarah.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/af_sarah.bin",
        bytes: 522_240,
        sha256: "4409fbc125afabacc615d94db5398d847006a737b0247d6892b7a9a0007a2f0a",
    },
    VoiceFile {
        name: "kokoro-82m/voices/am_michael.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/am_michael.bin",
        bytes: 522_240,
        sha256: "1d1f21dd8da39c30705cd4c75d039d265e9bc4a2a93ed09bc9e1b1225eb95ba1",
    },
    VoiceFile {
        name: "kokoro-82m/voices/am_adam.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/am_adam.bin",
        bytes: 522_240,
        sha256: "162b035ed91cfc48b6046982184c645f72edcdd1b82843347f605d7bf7b15716",
    },
    VoiceFile {
        name: "kokoro-82m/voices/bf_emma.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/bf_emma.bin",
        bytes: 522_240,
        sha256: "669fe0647f9dd04fcab92f1439a40eeb4c8b4ab1f82e4996fe3d918ce4a63b73",
    },
    VoiceFile {
        name: "kokoro-82m/voices/bm_george.bin",
        url: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main/voices/bm_george.bin",
        bytes: 522_240,
        sha256: "c4b235a4c1f2cd3b939fed08b899ce9385638b763f7b73a59616c4fc9bd6c9bc",
    },
];

const PIPER_LESSAC_FILES: &[VoiceFile] = &[
    VoiceFile {
        name: "piper/en_US-lessac-medium.onnx",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/lessac/medium/en_US-lessac-medium.onnx",
        bytes: 63_201_294,
        sha256: "5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f",
    },
    VoiceFile {
        name: "piper/en_US-lessac-medium.onnx.json",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/lessac/medium/en_US-lessac-medium.onnx.json",
        bytes: 4_885,
        sha256: "efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0",
    },
];

const PIPER_RYAN_FILES: &[VoiceFile] = &[
    VoiceFile {
        name: "piper/en_US-ryan-medium.onnx",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/ryan/medium/en_US-ryan-medium.onnx",
        bytes: 63_221_984,
        sha256: "33b53106e049f68a51f014e4fa10bf5a04e0f7d6668692dc05228cc4554c1d71",
    },
    VoiceFile {
        name: "piper/en_US-ryan-medium.onnx.json",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/ryan/medium/en_US-ryan-medium.onnx.json",
        bytes: 6_382,
        sha256: "d29061675e660113d51f81650e922134d94cab750271f9ce2bcb05121f925a60",
    },
];

const PIPER_CORI_FILES: &[VoiceFile] = &[
    VoiceFile {
        name: "piper/en_GB-cori-medium.onnx",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_GB/cori/medium/en_GB-cori-medium.onnx",
        bytes: 63_221_984,
        sha256: "2e0a55e140de672aa19b182602b407607bd2e6c35fc6020c0b1516053c02e995",
    },
    VoiceFile {
        name: "piper/en_GB-cori-medium.onnx.json",
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_GB/cori/medium/en_GB-cori-medium.onnx.json",
        bytes: 6_354,
        sha256: "7204f5ead17759278419129290e51ebb414f09f7ac6cd0e567532592956bbbac",
    },
];

pub const VOICE_MODELS: &[VoiceModelSpec] = &[
    VoiceModelSpec {
        id: VoiceModelId::Supertonic2,
        name: "Supertonic 2 — Studio CPU (10 Voices)",
        backend: VoiceBackend::NativeCpu,
        summary: "Studio-grade 44.1 kHz neural TTS with rich, natural cadence across 10 voices (5 female, 5 male). Runs directly inside k-pdf on CPU with zero external dependencies.",
        what_to_know: "Best zero-setup default for research papers and long documents. Uses direct Unicode text input (no espeak-ng needed), so technical acronyms and punctuation work reliably out of the box. Uses ~500 MB RAM while speaking and frees it when Read Aloud closes.",
        setup_instructions: "1. Click Download below (267 MB, SHA-256 verified).\n2. Click 'Use this voice' and pick any speaker (F1 Calm or M1 Clear are great for papers) from the Read Aloud player bar.\n3. Runs 100% offline inside k-pdf — no Python, Docker, or GPU required.",
        languages: "English, Spanish, French, Portuguese, Korean",
        quality: "44.1 kHz studio · natural ups and downs",
        architecture: "66M flow-matching latent TTS (4 ONNX modules on pure-Rust RTen)",
        license: "Open RAIL-M (weights) / MIT (code)",
        source: "Supertone/supertonic-2 (Hugging Face)",
        hardware: HardwareReq {
            min_ram_gb: 2,
            rec_ram_gb: 4,
            min_vram_gb: 0,
            rec_vram_gb: 0,
            min_cpu_cores: 2,
            min_cpu_ram_gb: 2,
            cpu_speed_note: "~0.3–0.6s/sentence",
            disk_mb: 270,
            summary: "CPU native · 2 GB RAM min (4 GB rec) · 267 MB disk · no GPU needed",
        },
        benefits_from_espeak: false,
        files: SUPERTONIC_2_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::Kokoro82m,
        name: "Kokoro-82M v1.0 — Audiobook CPU (8 Voices)",
        backend: VoiceBackend::NativeCpu,
        summary: "Top-rated open-weights 82M StyleTTS2 model with lifelike audiobook cadence, phrasing, and stress across 8 American & British voices. Runs natively in pure Rust on CPU.",
        what_to_know: "Widely regarded as the best quality-per-MB model for long-form reading. Downloads the full-precision 325 MB ONNX model + 8 voice styles (Heart, Bella, Nicole, Sarah, Michael, Adam, Emma, George) and synthesizes ~5–7x faster than real time on a modern CPU. Uses espeak-ng for sharpest IPA pronunciation if installed (falls back to built-in G2P otherwise).",
        setup_instructions: "1. Click Download below (~330 MB, SHA-256 verified).\n2. Optional (recommended for best pronunciation): install `espeak-ng` — on Windows click 'Install espeak-ng' below or run `winget install eSpeak-NG.eSpeak-NG`; on Linux `sudo apt install espeak-ng` / `sudo dnf install espeak-ng`; on macOS `brew install espeak-ng`.\n3. Click 'Use this voice' and switch between 8 US/UK voices right in the player bar.",
        languages: "English (US & UK) — 8 curated voices",
        quality: "24 kHz studio · top-tier audiobook cadence & prosody",
        architecture: "82M StyleTTS2 + iSTFTNet (FP32 ONNX on pure-Rust RTen)",
        license: "Apache-2.0",
        source: "onnx-community/Kokoro-82M-v1.0-ONNX (Hugging Face)",
        hardware: HardwareReq {
            min_ram_gb: 2,
            rec_ram_gb: 4,
            min_vram_gb: 0,
            rec_vram_gb: 0,
            min_cpu_cores: 2,
            min_cpu_ram_gb: 2,
            cpu_speed_note: "~0.4–0.8s/sentence",
            disk_mb: 335,
            summary: "CPU native · 2 GB RAM min (4 GB rec) · 330 MB disk · no GPU needed",
        },
        benefits_from_espeak: true,
        files: KOKORO_82M_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperLessac,
        name: "Piper VITS — Lessac (Compact US Female)",
        backend: VoiceBackend::NativeCpu,
        summary: "Fast, ultra-lightweight (~63 MB) neural English voice. Quarter the download size and half the RAM of studio models; ideal for older laptops.",
        what_to_know: "Fastest startup and lowest memory use of all neural options. Cadence is slightly more uniform than Kokoro-82M or Supertonic 2, but very clear and responsive even on low-power CPUs.",
        setup_instructions: "1. Click Download below (~63 MB, SHA-256 verified).\n2. Optional (improves pronunciation): install `espeak-ng` — on Windows click 'Install espeak-ng' above or run `winget install eSpeak-NG.eSpeak-NG`; on Linux `sudo apt install espeak-ng`; on macOS `brew install espeak-ng`.\n3. Click 'Use this voice' — runs 100% offline inside k-pdf.",
        languages: "English (US)",
        quality: "22.05 kHz neural · fast & low-memory on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on pure-Rust RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_US-lessac-medium)",
        hardware: HardwareReq {
            min_ram_gb: 1,
            rec_ram_gb: 2,
            min_vram_gb: 0,
            rec_vram_gb: 0,
            min_cpu_cores: 1,
            min_cpu_ram_gb: 1,
            cpu_speed_note: "~0.1–0.2s/sentence",
            disk_mb: 65,
            summary: "CPU native · 1 GB RAM min (2 GB rec) · 63 MB disk · runs on any CPU",
        },
        benefits_from_espeak: true,
        files: PIPER_LESSAC_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperRyan,
        name: "Piper VITS — Ryan (Compact US Male)",
        backend: VoiceBackend::NativeCpu,
        summary: "Clear, warm American English male neural voice (~63 MB) optimized for long-form reading with minimal RAM.",
        what_to_know: "Lightweight CPU-native male voice with instant per-sentence latency. Great for older machines or battery-constrained laptops.",
        setup_instructions: "1. Click Download below (~63 MB, SHA-256 verified).\n2. Optional (improves pronunciation): install `espeak-ng` — on Windows click 'Install espeak-ng' above or run `winget install eSpeak-NG.eSpeak-NG`; on Linux `sudo apt install espeak-ng`; on macOS `brew install espeak-ng`.\n3. Click 'Use this voice' — runs 100% offline inside k-pdf.",
        languages: "English (US)",
        quality: "22.05 kHz neural · fast & low-memory on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on pure-Rust RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_US-ryan-medium)",
        hardware: HardwareReq {
            min_ram_gb: 1,
            rec_ram_gb: 2,
            min_vram_gb: 0,
            rec_vram_gb: 0,
            min_cpu_cores: 1,
            min_cpu_ram_gb: 1,
            cpu_speed_note: "~0.1–0.2s/sentence",
            disk_mb: 65,
            summary: "CPU native · 1 GB RAM min (2 GB rec) · 63 MB disk · runs on any CPU",
        },
        benefits_from_espeak: true,
        files: PIPER_RYAN_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperCori,
        name: "Piper VITS — Cori (Compact UK Female)",
        backend: VoiceBackend::NativeCpu,
        summary: "Natural British English female neural voice (~63 MB) with clear articulation and low memory footprint.",
        what_to_know: "Compact UK English voice that runs smoothly on any CPU with minimal memory overhead.",
        setup_instructions: "1. Click Download below (~63 MB, SHA-256 verified).\n2. Optional (improves pronunciation): install `espeak-ng` — on Windows click 'Install espeak-ng' above or run `winget install eSpeak-NG.eSpeak-NG`; on Linux `sudo apt install espeak-ng`; on macOS `brew install espeak-ng`.\n3. Click 'Use this voice' — runs 100% offline inside k-pdf.",
        languages: "English (UK)",
        quality: "22.05 kHz neural · fast & low-memory on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on pure-Rust RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_GB-cori-medium)",
        hardware: HardwareReq {
            min_ram_gb: 1,
            rec_ram_gb: 2,
            min_vram_gb: 0,
            rec_vram_gb: 0,
            min_cpu_cores: 1,
            min_cpu_ram_gb: 1,
            cpu_speed_note: "~0.1–0.2s/sentence",
            disk_mb: 65,
            summary: "CPU native · 1 GB RAM min (2 GB rec) · 63 MB disk · runs on any CPU",
        },
        benefits_from_espeak: true,
        files: PIPER_CORI_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::Chatterbox,
        name: "Chatterbox (Resemble AI) — Auto-Managed GPU / CPU",
        backend: VoiceBackend::LocalServer {
            default_endpoint: "http://127.0.0.1:8004",
            api_model: "chatterbox",
            default_voice: "default",
        },
        summary: "Human-like, expressive 350M Turbo / 500M neural TTS with natural cadence. k-pdf installs and manages its isolated runtime automatically (GPU or CPU).",
        what_to_know: "Clicking 'Auto-install & set up' creates an isolated Python environment inside your voices folder, installs hardware-matched PyTorch (CUDA/ROCm/Metal or lightweight CPU wheels) + `chatterbox-tts`, and starts/stops the model automatically whenever you use Read Aloud. Runs in <1s/sentence on GPU or ~3–10s/sentence on a fast desktop CPU.",
        setup_instructions: "1. Click 'Auto-install & set up' below — k-pdf creates an isolated venv inside your voices folder (never touches global Python) and selects GPU or CPU wheels based on your hardware.\n2. Press Play in Read Aloud: k-pdf starts Chatterbox automatically (first run downloads model weights from Hugging Face) and stops it when you close Read Aloud to free memory.\n3. Advanced: you can still point the custom URL at an external server if you prefer.",
        languages: "English (Turbo 350M) / 23+ languages (Multilingual 500M)",
        quality: "24 kHz studio · expressive & human-like",
        architecture: "350M Turbo / 500M Llama backbone + S3Gen flow matching (PyTorch)",
        license: "MIT",
        source: "ResembleAI/chatterbox (PyPI: chatterbox-tts)",
        hardware: HardwareReq {
            min_ram_gb: 8,
            rec_ram_gb: 16,
            min_vram_gb: 4,
            rec_vram_gb: 10,
            min_cpu_cores: 8,
            min_cpu_ram_gb: 16,
            cpu_speed_note: "~3–10s/sentence on desktop CPU",
            disk_mb: 3500,
            summary: "GPU 4 GB+ VRAM rec (or 8+ core CPU / 16 GB RAM slow mode) · ~3.5 GB disk",
        },
        benefits_from_espeak: false,
        files: &[],
    },
    VoiceModelSpec {
        id: VoiceModelId::Orpheus3b,
        name: "Orpheus 3B (Canopy Labs) — Auto-Managed GPU / CPU",
        backend: VoiceBackend::LocalServer {
            default_endpoint: "http://127.0.0.1:5005",
            api_model: "orpheus",
            default_voice: "tara",
        },
        summary: "3B Llama-3 Speech-LLM with human-level intonation and 8 voices (Tara, Leah, Leo, Dan, etc.). Auto-managed via `orpheus-cpp` (GGUF + SNAC) on GPU or CPU.",
        what_to_know: "Clicking 'Auto-install & set up' installs `orpheus-cpp` + hardware-matched `llama-cpp-python` (CUDA/Metal/CPU) inside an isolated venv. Uses quantized GGUF weights so it runs cleanly on consumer GPUs (4 GB+ VRAM) as well as high-RAM multi-core CPUs (~6–15s/sentence). Starts automatically when you press Play and shuts down when Read Aloud closes.",
        setup_instructions: "1. Click 'Auto-install & set up' below — k-pdf installs `orpheus-cpp` and `llama-cpp-python` into an isolated venv in your voices folder.\n2. Pick a voice (e.g. Tara or Leo) in the Read Aloud player bar and press Play: k-pdf downloads the GGUF weights on first start, runs Orpheus automatically, and stops it when closed.\n3. Advanced: you can also point the custom URL at an existing Orpheus-FastAPI server.",
        languages: "English (plus multilingual fine-tunes)",
        quality: "24 kHz Speech-LLM · human-level intonation & emotion",
        architecture: "3B Llama-3 quantized GGUF Speech-LLM + SNAC decoder (llama.cpp)",
        license: "Apache-2.0",
        source: "canopylabs/orpheus-3b-0.1-ft (PyPI: orpheus-cpp)",
        hardware: HardwareReq {
            min_ram_gb: 8,
            rec_ram_gb: 16,
            min_vram_gb: 4,
            rec_vram_gb: 8,
            min_cpu_cores: 8,
            min_cpu_ram_gb: 16,
            cpu_speed_note: "~6–15s/sentence in GGUF CPU mode",
            disk_mb: 4000,
            summary: "GPU 4 GB+ VRAM rec (or 8+ core CPU / 16 GB RAM GGUF mode) · ~4 GB disk",
        },
        benefits_from_espeak: false,
        files: &[],
    },
    VoiceModelSpec {
        id: VoiceModelId::F5Tts,
        name: "F5-TTS (Diffusion Flow-Matching) — Auto-Managed GPU / CPU",
        backend: VoiceBackend::LocalServer {
            default_endpoint: "http://127.0.0.1:8000",
            api_model: "f5-tts",
            default_voice: "default",
        },
        summary: "335M Diffusion Transformer (DiT) flow-matching TTS with Vocos 24 kHz vocoder. k-pdf installs and launches its isolated runtime automatically (GPU or CPU).",
        what_to_know: "Clicking 'Auto-install & set up' installs PyTorch + `f5-tts` in an isolated venv inside your voices folder. Automatically uses 32 diffusion steps on GPU/Metal and tunes down to 16 steps on CPU for 2x faster synthesis (~8–20s/sentence on a fast desktop CPU). Starts on Play and frees memory when Read Aloud closes.",
        setup_instructions: "1. Click 'Auto-install & set up' below — k-pdf creates an isolated venv and installs `f5-tts` with hardware-matched PyTorch.\n2. Press Play in Read Aloud: k-pdf starts F5-TTS automatically (first run downloads weights from Hugging Face) and shuts it down when Read Aloud closes.\n3. Advanced: override the custom URL to connect to a remote GPU host instead.",
        languages: "English, Chinese (plus community checkpoints)",
        quality: "24 kHz diffusion · natural pacing & clarity",
        architecture: "335M Diffusion Transformer (DiT) + Vocos vocoder (PyTorch)",
        license: "MIT",
        source: "SWivid/F5-TTS (PyPI: f5-tts)",
        hardware: HardwareReq {
            min_ram_gb: 8,
            rec_ram_gb: 16,
            min_vram_gb: 4,
            rec_vram_gb: 8,
            min_cpu_cores: 8,
            min_cpu_ram_gb: 16,
            cpu_speed_note: "~8–20s/sentence (16-step CPU mode)",
            disk_mb: 3200,
            summary: "GPU 4 GB+ VRAM rec (or 8+ core CPU / 16 GB RAM slow mode) · ~3.2 GB disk",
        },
        benefits_from_espeak: false,
        files: &[],
    },
    VoiceModelSpec {
        id: VoiceModelId::SesameCsm,
        name: "Sesame CSM-1B (Conversational) — Auto-Managed GPU / CPU",
        backend: VoiceBackend::LocalServer {
            default_endpoint: "http://127.0.0.1:8001",
            api_model: "csm-1b",
            default_voice: "0",
        },
        summary: "Sesame's 1.6B Conversational Speech Model + Mimi 24 kHz codec via Hugging Face Transformers. Auto-managed on GPU, Apple Silicon, or high-core CPU.",
        what_to_know: "Clicking 'Auto-install & set up' installs PyTorch + Hugging Face `transformers>=4.52.1` inside an isolated venv. Note: `sesame/csm-1b` is a gated Hugging Face repository — you must accept its license on huggingface.co/sesame/csm-1b and be logged in (`huggingface-cli login` or `HF_TOKEN`). Very fast on GPU/Apple Silicon, but very slow (~15–45s/sentence) on x86 CPU.",
        setup_instructions: "1. Accept the license at https://huggingface.co/sesame/csm-1b and run `huggingface-cli login` (or set `HF_TOKEN`).\n2. Click 'Auto-install & set up' below — k-pdf installs PyTorch + `transformers` in an isolated venv.\n3. Press Play in Read Aloud: k-pdf starts CSM-1B automatically and shuts it down when Read Aloud closes.",
        languages: "English",
        quality: "24 kHz Mimi codec · lifelike conversational cadence",
        architecture: "1.6B Llama multimodal backbone + Mimi audio decoder (Transformers)",
        license: "Apache-2.0 (gated Hugging Face repo)",
        source: "sesame/csm-1b (Hugging Face Transformers)",
        hardware: HardwareReq {
            min_ram_gb: 8,
            rec_ram_gb: 16,
            min_vram_gb: 4,
            rec_vram_gb: 8,
            min_cpu_cores: 12,
            min_cpu_ram_gb: 16,
            cpu_speed_note: "~15–45s/sentence on x86 CPU (GPU strongly recommended)",
            disk_mb: 5000,
            summary: "GPU / Apple Silicon 4–8 GB+ VRAM strongly rec (very slow on CPU) · ~5 GB disk",
        },
        benefits_from_espeak: false,
        files: &[],
    },
];

/// Saved Read Aloud preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct TtsSettings {
    pub model: VoiceModelId,
    /// Speaker style for multi-speaker models (e.g. `"F1"` for Supertonic 2, `"af_heart"` for Kokoro-82M).
    pub speaker: String,
    /// Speaking rate (`0.75`..=`2.0`, default `1.0`).
    pub speed: f32,
    /// Reading mode (`Content` or `Everything`).
    pub mode: ReadMode,
    /// How math symbols & equations are verbalized (`Deterministic` by default, or opt-in `HybridLlm`).
    pub math_engine: MathSpeechEngine,
    /// Selected CPU GGUF model when `math_engine == MathSpeechEngine::HybridLlm`.
    pub llm_model: LlmModelId,
    /// Optional external OpenAI-compatible `/v1/chat/completions` URL (e.g. Ollama or custom llama-server).
    pub llm_endpoint: String,
    /// Optional user-chosen folder for storing and loading native CPU voice models.
    pub custom_dir: Option<PathBuf>,
    /// Per-model custom OpenAI-compatible server URLs (`model-id -> http://...`).
    pub endpoints: BTreeMap<String, String>,
}

impl Default for TtsSettings {
    fn default() -> Self {
        TtsSettings {
            model: VoiceModelId::Supertonic2,
            speaker: "F1".into(),
            speed: 1.0,
            mode: ReadMode::Content,
            math_engine: MathSpeechEngine::Deterministic,
            llm_model: LlmModelId::Qwen3_0_6B,
            llm_endpoint: String::new(),
            custom_dir: None,
            endpoints: BTreeMap::new(),
        }
    }
}

impl TtsSettings {
    pub fn load() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = settings_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = self.format();
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, content)?;
        std::fs::rename(&tmp, &path)
    }

    /// Returns the effective endpoint URL for a `LocalServer` model (custom override or default).
    pub fn endpoint_for(&self, id: VoiceModelId) -> String {
        if let Some(custom) = self.endpoints.get(id.id())
            && !custom.trim().is_empty()
        {
            return custom.trim().to_string();
        }
        match id.spec().backend {
            VoiceBackend::LocalServer { default_endpoint, .. } => default_endpoint.to_string(),
            VoiceBackend::NativeCpu => String::new(),
        }
    }

    /// Sets or resets (when empty or equal to default) the custom endpoint for `id`.
    pub fn set_endpoint_for(&mut self, id: VoiceModelId, url: &str) {
        let trimmed = url.trim();
        let default = match id.spec().backend {
            VoiceBackend::LocalServer { default_endpoint, .. } => default_endpoint,
            VoiceBackend::NativeCpu => "",
        };
        if trimmed.is_empty() || trimmed == default {
            self.endpoints.remove(id.id());
        } else {
            self.endpoints.insert(id.id().to_string(), trimmed.to_string());
        }
    }

    /// Returns a valid speaker ID for `id`, falling back to `id.default_speaker()`
    /// when the saved speaker belongs to a different model family.
    pub fn effective_speaker_for(&self, id: VoiceModelId) -> String {
        let speakers = id.speakers();
        if speakers.is_empty() {
            return id.default_speaker().to_string();
        }
        if speakers.iter().any(|s| s.id == self.speaker) {
            self.speaker.clone()
        } else {
            speakers[0].id.to_string()
        }
    }

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim();
            let v = v.trim();
            if let Some(model_key) = k.strip_prefix("endpoint.") {
                if !model_key.is_empty() && !v.is_empty() {
                    s.endpoints.insert(model_key.to_string(), v.to_string());
                }
                continue;
            }
            match k {
                "model" => {
                    if let Some(id) = VoiceModelId::from_id(v) {
                        s.model = id;
                    }
                }
                "speaker" if !v.is_empty() => s.speaker = v.to_string(),
                "speed" => {
                    if let Ok(sp) = v.parse::<f32>()
                        && sp.is_finite()
                    {
                        s.speed = sp.clamp(0.5, 2.5);
                    }
                }
                "mode" => {
                    if let Some(m) = ReadMode::from_id(v) {
                        s.mode = m;
                    }
                }
                "math_engine" => {
                    if let Some(e) = MathSpeechEngine::from_id(v) {
                        s.math_engine = e;
                    }
                }
                "llm_model" => {
                    if let Some(id) = LlmModelId::from_id(v) {
                        s.llm_model = id;
                    }
                }
                "llm_endpoint" if !v.is_empty() => s.llm_endpoint = v.to_string(),
                "dir" if !v.is_empty() => s.custom_dir = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        s
    }

    fn format(&self) -> String {
        let mut out = format!(
            "model={}\nspeaker={}\nspeed={:.2}\nmode={}\nmath_engine={}\nllm_model={}\n",
            self.model.id(),
            self.speaker,
            self.speed,
            self.mode.id(),
            self.math_engine.id(),
            self.llm_model.id(),
        );
        if !self.llm_endpoint.trim().is_empty() {
            out.push_str(&format!("llm_endpoint={}\n", self.llm_endpoint.trim()));
        }
        if let Some(dir) = &self.custom_dir {
            out.push_str(&format!("dir={}\n", dir.display()));
        }
        for (k, v) in &self.endpoints {
            out.push_str(&format!("endpoint.{k}={v}\n"));
        }
        out
    }
}

fn settings_path() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("k-pdf").join("tts"))
}

/// Default per-user writable folder where downloaded voice models live.
pub fn user_voices_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))?;
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("k-pdf").join("voices"))
}

/// Directories searched for native CPU voice models, in priority order.
pub fn voice_dirs_with(custom_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env) = std::env::var("K_PDF_TTS_MODELS")
        && !env.trim().is_empty()
    {
        dirs.push(PathBuf::from(env));
    }
    if let Some(c) = custom_dir {
        dirs.push(c.to_path_buf());
    }
    if let Some(u) = user_voices_dir() {
        dirs.push(u);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.join("voices"));
        if let Some(prefix) = dir.parent() {
            dirs.push(prefix.join("share/k-pdf/voices"));
        }
    }
    dirs
}

/// Finds the first directory containing all files for a native CPU model `id`.
pub fn find_voice_model(id: VoiceModelId, custom_dir: Option<&Path>) -> Option<PathBuf> {
    let spec = id.spec();
    if !matches!(spec.backend, VoiceBackend::NativeCpu) {
        return None;
    }
    voice_dirs_with(custom_dir).into_iter().find(|d| spec.is_present_in(d))
}

/// Resolves the active voice model from `settings` (honoring `K_PDF_TTS_MODEL`).
/// For `LocalServer` models selected by the user, returns the directory containing
/// its auto-managed runtime if installed (or `PathBuf::new()` when connecting to
/// an external server); for `NativeCpu` models, resolves the directory containing
/// the installed ONNX files (or falls back to any other installed voice).
pub fn find_active_voice_model(settings: &TtsSettings) -> Option<(PathBuf, VoiceModelId)> {
    let preferred = std::env::var("K_PDF_TTS_MODEL")
        .ok()
        .and_then(|s| VoiceModelId::from_id(&s))
        .unwrap_or(settings.model);
    if preferred.is_local_server() {
        let dir = super::managed::find_managed_runtime(preferred, settings.custom_dir.as_deref())
            .unwrap_or_default();
        return Some((dir, preferred));
    }
    if let Some(dir) = find_voice_model(preferred, settings.custom_dir.as_deref()) {
        return Some((dir, preferred));
    }
    for id in VoiceModelId::ALL {
        if id != preferred
            && !id.is_local_server()
            && let Some(dir) = find_voice_model(id, settings.custom_dir.as_deref())
        {
            return Some((dir, id));
        }
    }
    None
}

/// Verifies a file's SHA-256 digest using k-pdf's built-in SHA-256 implementation.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let digest = crate::crypt::hash::sha256(&data);
    let mut actual = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut actual, "{b:02x}");
    }
    if actual.eq_ignore_ascii_case(expected_hex) {
        Ok(())
    } else {
        Err(format!("SHA-256 mismatch for {}: expected {expected_hex}, got {actual}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let mut endpoints = BTreeMap::new();
        endpoints.insert("chatterbox".into(), "http://127.0.0.1:9004".into());
        let s = TtsSettings {
            model: VoiceModelId::Kokoro82m,
            speaker: "af_heart".into(),
            speed: 1.25,
            mode: ReadMode::Everything,
            math_engine: MathSpeechEngine::HybridLlm,
            llm_model: LlmModelId::Gemma3_1B,
            llm_endpoint: "http://127.0.0.1:11434".into(),
            custom_dir: Some(PathBuf::from("/tmp/my-voices")),
            endpoints,
        };
        let parsed = TtsSettings::parse(&s.format());
        assert_eq!(parsed, s);
        assert_eq!(parsed.endpoint_for(VoiceModelId::Chatterbox), "http://127.0.0.1:9004");
        assert_eq!(parsed.endpoint_for(VoiceModelId::Orpheus3b), "http://127.0.0.1:5005");
    }

    #[test]
    fn all_voice_model_ids_parse_round_trip() {
        for id in VoiceModelId::ALL {
            assert_eq!(VoiceModelId::from_id(id.id()), Some(id));
            let spec = id.spec();
            assert!(!spec.what_to_know.is_empty());
            assert!(!spec.setup_instructions.is_empty());
            for file in spec.files {
                assert_eq!(file.sha256.len(), 64, "invalid SHA-256 length for {}", file.name);
                assert!(
                    file.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                    "non-hex SHA-256 for {}",
                    file.name
                );
            }
        }
    }
}
