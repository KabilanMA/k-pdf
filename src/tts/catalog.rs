//! Catalog of downloadable neural Read Aloud voice models, persistent viewer
//! settings, folder lookup, and SHA-256 verification.

use std::path::{Path, PathBuf};

use crate::read::ReadMode;

/// Which neural TTS voice model to use for Read Aloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VoiceModelId {
    /// Supertone Supertonic 2: expressive 44.1 kHz studio speech with 10
    /// speakers (5 female, 5 male), 5 languages, zero external phonemizer.
    #[default]
    Supertonic2,
    /// Piper VITS (`en_US-lessac-medium`): compact 60 MB US English female voice.
    PiperLessac,
    /// Piper VITS (`en_US-ryan-medium`): compact 60 MB US English male voice.
    PiperRyan,
    /// Piper VITS (`en_GB-cori-medium`): compact 60 MB British English female voice.
    PiperCori,
}

impl VoiceModelId {
    pub const ALL: [VoiceModelId; 4] = [
        VoiceModelId::Supertonic2,
        VoiceModelId::PiperLessac,
        VoiceModelId::PiperRyan,
        VoiceModelId::PiperCori,
    ];

    pub fn id(self) -> &'static str {
        match self {
            VoiceModelId::Supertonic2 => "supertonic-2",
            VoiceModelId::PiperLessac => "piper-lessac",
            VoiceModelId::PiperRyan => "piper-ryan",
            VoiceModelId::PiperCori => "piper-cori",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "supertonic-2" | "supertonic" | "supertonic2" => Some(VoiceModelId::Supertonic2),
            "piper-lessac" | "lessac" => Some(VoiceModelId::PiperLessac),
            "piper-ryan" | "ryan" => Some(VoiceModelId::PiperRyan),
            "piper-cori" | "cori" => Some(VoiceModelId::PiperCori),
            _ => None,
        }
    }

    pub fn spec(self) -> &'static VoiceModelSpec {
        VOICE_MODELS.iter().find(|m| m.id == self).unwrap()
    }
}

/// One downloadable file belonging to a voice model.
#[derive(Clone, Copy, Debug)]
pub struct VoiceFile {
    /// Relative path inside the voices directory (may include a subfolder like `supertonic-2/...`).
    pub name: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// Built-in speaker style option for multi-speaker models (Supertonic 2).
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

/// Full metadata shown to users in the Read Aloud Voices dialog.
#[derive(Clone, Copy, Debug)]
pub struct VoiceModelSpec {
    pub id: VoiceModelId,
    pub name: &'static str,
    pub summary: &'static str,
    pub languages: &'static str,
    pub quality: &'static str,
    pub architecture: &'static str,
    pub license: &'static str,
    pub source: &'static str,
    pub files: &'static [VoiceFile],
}

impl VoiceModelSpec {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    pub fn is_present_in(&self, dir: &Path) -> bool {
        self.files.iter().all(|f| dir.join(f.name).is_file())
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
        sha256: "d29061675e660113d51f81650e922134d704cab750271f9ce2bcb05121f925a60",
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
        name: "Supertonic 2 (Studio — 10 Expressive Voices)",
        summary: "Studio-grade 44.1 kHz neural TTS with rich, natural cadence and intonation across 10 voices (5 female, 5 male). Runs directly on CPU with no external speech tools needed.",
        languages: "English, Spanish, French, Portuguese, Korean",
        quality: "44.1 kHz studio · most natural ups and downs",
        architecture: "66M flow-matching latent TTS (4 ONNX modules on RTen)",
        license: "Open RAIL-M (weights) / MIT (code)",
        source: "Supertone/supertonic-2 (Hugging Face)",
        files: SUPERTONIC_2_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperLessac,
        name: "Piper VITS — Lessac (Compact US Female)",
        summary: "Fast, low-memory neural English voice with natural phrasing. Quarter the download size and half the RAM of studio models.",
        languages: "English (US)",
        quality: "22.05 kHz neural · expressive & fast on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_US-lessac-medium)",
        files: PIPER_LESSAC_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperRyan,
        name: "Piper VITS — Ryan (Compact US Male)",
        summary: "Clear, warm American English male neural voice optimized for long-form reading with low memory use.",
        languages: "English (US)",
        quality: "22.05 kHz neural · expressive & fast on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_US-ryan-medium)",
        files: PIPER_RYAN_FILES,
    },
    VoiceModelSpec {
        id: VoiceModelId::PiperCori,
        name: "Piper VITS — Cori (Compact UK Female)",
        summary: "Natural British English female neural voice with clear articulation and low memory footprint.",
        languages: "English (UK)",
        quality: "22.05 kHz neural · expressive & fast on CPU",
        architecture: "VITS end-to-end neural TTS (ONNX on RTen)",
        license: "MIT / public-domain dataset",
        source: "rhasspy/piper-voices (en_GB-cori-medium)",
        files: PIPER_CORI_FILES,
    },
];

/// Saved Read Aloud preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct TtsSettings {
    pub model: VoiceModelId,
    /// Speaker style for multi-speaker models (e.g. `"F1"`..`"M5"` for Supertonic 2).
    pub speaker: String,
    /// Speaking rate (`0.75`..=`2.0`, default `1.0`).
    pub speed: f32,
    /// Reading mode (`Content` or `Everything`).
    pub mode: ReadMode,
    /// Optional user-chosen folder for storing and loading voice models.
    pub custom_dir: Option<PathBuf>,
}

impl Default for TtsSettings {
    fn default() -> Self {
        TtsSettings {
            model: VoiceModelId::Supertonic2,
            speaker: "F1".into(),
            speed: 1.0,
            mode: ReadMode::Content,
            custom_dir: None,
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

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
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
                "dir" if !v.is_empty() => s.custom_dir = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        s
    }

    fn format(&self) -> String {
        let mut out = format!(
            "model={}\nspeaker={}\nspeed={:.2}\nmode={}\n",
            self.model.id(),
            self.speaker,
            self.speed,
            self.mode.id(),
        );
        if let Some(dir) = &self.custom_dir {
            out.push_str(&format!("dir={}\n", dir.display()));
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

/// Directories searched for voice models, in priority order.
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

/// Finds the first directory containing all files for `id`.
pub fn find_voice_model(id: VoiceModelId, custom_dir: Option<&Path>) -> Option<PathBuf> {
    let spec = id.spec();
    voice_dirs_with(custom_dir).into_iter().find(|d| spec.is_present_in(d))
}

/// Resolves the active voice model from `settings` (honoring `K_PDF_TTS_MODEL`,
/// or falling back to any other installed neural voice).
pub fn find_active_voice_model(settings: &TtsSettings) -> Option<(PathBuf, VoiceModelId)> {
    let preferred = std::env::var("K_PDF_TTS_MODEL")
        .ok()
        .and_then(|s| VoiceModelId::from_id(&s))
        .unwrap_or(settings.model);
    if let Some(dir) = find_voice_model(preferred, settings.custom_dir.as_deref()) {
        return Some((dir, preferred));
    }
    for id in VoiceModelId::ALL {
        if id != preferred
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
        let s = TtsSettings {
            model: VoiceModelId::PiperLessac,
            speaker: "M2".into(),
            speed: 1.25,
            mode: ReadMode::Everything,
            custom_dir: Some(PathBuf::from("/tmp/my-voices")),
        };
        let parsed = TtsSettings::parse(&s.format());
        assert_eq!(parsed, s);
    }
}
