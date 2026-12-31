//! OCR model catalog, metadata, SHA-256 verification and persisted user
//! configuration (selected model and optional custom models directory).

use std::path::{Path, PathBuf};

/// One downloadable file belonging to an OCR model.
#[derive(Clone, Copy, Debug)]
pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

/// Supported OCR model packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ModelId {
    /// Built-in ocrs models (Latin script, ~12 MB).
    #[default]
    Ocrs,
    /// PaddleOCR PP-OCRv6 Mobile Tiny ONNX (49 languages, ~6 MB).
    PpOcrV6Tiny,
    /// PaddleOCR PP-OCRv6 Mobile Small ONNX (50 languages incl. Japanese, ~30 MB).
    PpOcrV6Small,
}

impl ModelId {
    pub const ALL: [ModelId; 3] = [ModelId::Ocrs, ModelId::PpOcrV6Tiny, ModelId::PpOcrV6Small];

    pub fn spec(self) -> &'static ModelSpec {
        match self {
            ModelId::Ocrs => &MODELS[0],
            ModelId::PpOcrV6Tiny => &MODELS[1],
            ModelId::PpOcrV6Small => &MODELS[2],
        }
    }

    pub fn key(self) -> &'static str {
        self.spec().key
    }

    pub fn from_key(key: &str) -> Option<ModelId> {
        let key = key.trim();
        Self::ALL.into_iter().find(|id| id.key().eq_ignore_ascii_case(key))
    }
}

/// Metadata describing an OCR model package for display and downloading.
#[derive(Clone, Copy, Debug)]
pub struct ModelSpec {
    pub id: ModelId,
    pub key: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub languages: &'static str,
    pub architecture: &'static str,
    pub license: &'static str,
    pub source: &'static str,
    pub files: &'static [ModelFile],
}

impl ModelSpec {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    /// True if all files for this model exist in `dir`.
    pub fn is_present_in(&self, dir: &Path) -> bool {
        self.files.iter().all(|f| dir.join(f.name).is_file())
    }
}

pub const MODELS: [ModelSpec; 3] = [
    ModelSpec {
        id: ModelId::Ocrs,
        key: "ocrs",
        name: "ocrs (Default — Latin)",
        summary: "Lightweight pure-Rust OCR engine bundled with k-pdf releases. Fast and accurate for English and European languages.",
        languages: "Latin script (English and European languages)",
        architecture: "ocrs detection + line recognition (ONNX on RTen)",
        license: "MIT / Apache-2.0",
        source: "ocrs-models (robertknight/ocrs)",
        files: &[
            ModelFile {
                name: "text-detection.onnx",
                url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
                sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
                bytes: 2_499_479,
            },
            ModelFile {
                name: "text-recognition.onnx",
                url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
                sha256: "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
                bytes: 9_713_177,
            },
        ],
    },
    ModelSpec {
        id: ModelId::PpOcrV6Tiny,
        key: "pp-ocrv6-tiny",
        name: "PP-OCRv6 Mobile (Tiny)",
        summary: "Ultra-compact multilingual mobile OCR tier from PaddleOCR v3.7 / RapidOCR. Smallest download and fastest CPU speed.",
        languages: "49 languages (Chinese, English, and 47 Latin scripts)",
        architecture: "PPLCNetV4 + DBNet + CTC (1.5M params, 6,904-char embedded dictionary)",
        license: "Apache-2.0",
        source: "RapidAI/RapidOCR v3.9.2 via Hugging Face (m92/rapidocr-pp-ocrv6-tiny-onnx)",
        files: &[
            ModelFile {
                name: "PP-OCRv6_det_tiny.onnx",
                url: "https://huggingface.co/m92/rapidocr-pp-ocrv6-tiny-onnx/resolve/main/PP-OCRv6_det_tiny.onnx",
                sha256: "f42c0fbd294d95eac1a550e131b277dac97462c8025fa4b6c3cec1b7894bd3d5",
                bytes: 1_829_618,
            },
            ModelFile {
                name: "PP-OCRv6_rec_tiny.onnx",
                url: "https://huggingface.co/m92/rapidocr-pp-ocrv6-tiny-onnx/resolve/main/PP-OCRv6_rec_tiny.onnx",
                sha256: "e16e242de5937ad92609223f19bc2aff3727ee40b095f996907c24749bad251b",
                bytes: 4_489_813,
            },
        ],
    },
    ModelSpec {
        id: ModelId::PpOcrV6Small,
        key: "pp-ocrv6-small",
        name: "PP-OCRv6 Mobile (Small)",
        summary: "Higher-accuracy multilingual mobile OCR tier from PaddleOCR v3.7 / RapidOCR. Adds Japanese and a wider 18,708-char dictionary.",
        languages: "50 languages (Chinese, Japanese, English, and 47 Latin scripts)",
        architecture: "PPLCNetV4 + LightSVTR + CTC (7.7M params, 18,708-char embedded dictionary)",
        license: "Apache-2.0",
        source: "RapidAI/RapidOCR v3.10.0 via Hugging Face (m92/rapidocr-pp-ocrv6-small-onnx)",
        files: &[
            ModelFile {
                name: "PP-OCRv6_det_small.onnx",
                url: "https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main/PP-OCRv6_det_small.onnx",
                sha256: "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f",
                bytes: 9_929_594,
            },
            ModelFile {
                name: "PP-OCRv6_rec_small.onnx",
                url: "https://huggingface.co/m92/rapidocr-pp-ocrv6-small-onnx/resolve/main/PP-OCRv6_rec_small.onnx",
                sha256: "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884",
                bytes: 21_234_383,
            },
        ],
    },
];

/// Persisted OCR settings (which model to use and an optional custom directory).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OcrSettings {
    pub model: ModelId,
    pub custom_dir: Option<PathBuf>,
}

fn settings_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let dir = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/state")))
    }?;
    Some(dir.join("k-pdf").join("ocr"))
}

impl OcrSettings {
    /// Loads saved OCR settings, or returns defaults if none were saved yet.
    pub fn load() -> OcrSettings {
        let raw = settings_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> OcrSettings {
        let mut settings = OcrSettings::default();
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "model" => {
                    if let Some(id) = ModelId::from_key(v) {
                        settings.model = id;
                    }
                }
                "dir" if !v.is_empty() => settings.custom_dir = Some(PathBuf::from(v)),
                _ => {}
            }
        }
        settings
    }

    pub fn serialize(&self) -> String {
        let mut out = format!("model={}\n", self.model.key());
        if let Some(dir) = &self.custom_dir
            && let Some(s) = dir.to_str()
            && !s.contains(['\n', '\r'])
        {
            out.push_str(&format!("dir={s}\n"));
        }
        out
    }

    /// Saves OCR settings atomically to the user's state folder.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(file) = settings_file() else {
            return Err(std::io::Error::other("could not determine user settings directory"));
        };
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, self.serialize())?;
        if let Err(e) = std::fs::rename(&tmp, &file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Directory where new downloads should be saved.
    pub fn target_dir(&self) -> Option<PathBuf> {
        self.custom_dir.clone().or_else(super::user_models_dir)
    }
}

/// Computes the lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = crate::crypt::hash::sha256(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Verifies that the file at `path` matches `expected_hex` (lowercase hex SHA-256).
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> std::io::Result<bool> {
    let bytes = std::fs::read(path)?;
    Ok(sha256_hex(&bytes).eq_ignore_ascii_case(expected_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let s = OcrSettings { model: ModelId::PpOcrV6Tiny, custom_dir: Some(PathBuf::from("/opt/ocr models")) };
        let parsed = OcrSettings::parse(&s.serialize());
        assert_eq!(parsed, s);
    }

    #[test]
    fn sha256_hex_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
