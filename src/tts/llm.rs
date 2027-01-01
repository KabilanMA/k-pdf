//! Optional hybrid CPU LLM verbalizer (`llama.cpp` + GGUF catalog) for Read Aloud.
//!
//! By default, `k-pdf` uses its fast, zero-setup deterministic math/symbol
//! verbalizer ([`crate::read_math`]). Users who want even more context-aware
//! phrasing across STEM fields (math proofs, algorithms, physics, chemistry,
//! finance) can opt into **Hybrid AI (`llama.cpp`)**:
//!
//! 1. Plain-prose sentences bypass the LLM completely (zero latency, zero extra CPU,
//!    zero hallucination risk, exact highlight synchronization).
//! 2. Sentences flagged with `SpeechUnit::has_math` are sent one at a time (with
//!    one preceding sentence as read-only context) to a local `llama-server`
//!    instance running a small CPU-quantized GGUF model (258 MB – 1.04 GB).
//! 3. Strict faithfulness guardrails reject assistant chatter, question-answering
//!    hijacks, truncation, or unexpanded symbols and fall back seamlessly to the
//!    deterministic `read_math` output.
//! 4. `llama-server` is started lazily only while Read Aloud is active and
//!    terminated automatically when Read Aloud closes.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::catalog::{verify_file_sha256, voice_dirs_with};
use super::hardware::{Compatibility, CompatibilityStatus, HardwareReport};

/// How Read Aloud converts mathematical symbols, scientific notation, and equations
/// into spoken text before passing sentences to the TTS voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MathSpeechEngine {
    /// Default fast, zero-setup deterministic rule engine (`src/read_math.rs`).
    #[default]
    Deterministic,
    /// Hybrid pipeline: deterministic layout + selective local CPU LLM (`llama.cpp`
    /// GGUF) for math/symbol-heavy sentences, with automatic deterministic fallback.
    HybridLlm,
}

impl MathSpeechEngine {
    pub fn id(self) -> &'static str {
        match self {
            MathSpeechEngine::Deterministic => "deterministic",
            MathSpeechEngine::HybridLlm => "hybrid-llm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MathSpeechEngine::Deterministic => "Rules (Default)",
            MathSpeechEngine::HybridLlm => "Hybrid AI",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "deterministic" | "rules" | "builtin" | "default" => Some(MathSpeechEngine::Deterministic),
            "hybrid-llm" | "hybrid" | "llm" | "ai" | "llama.cpp" | "llamacpp" => Some(MathSpeechEngine::HybridLlm),
            _ => None,
        }
    }
}

/// Curated catalog of small CPU-friendly GGUF models for Hybrid AI Read Aloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LlmModelId {
    /// Qwen3 0.6B (Q4_K_M, ~378 MB) — fast, modern, Apache-2.0 (recommended default).
    #[default]
    Qwen3_0_6B,
    /// SmolLM2 360M Instruct (Q4_K_M, ~258 MB) — ultra-lightest for low-RAM laptops.
    SmolLM2_360M,
    /// Qwen2.5 0.5B Instruct (Q4_K_M, ~469 MB) — snappy classic CPU instruct model.
    Qwen25_0_5B,
    /// Gemma 3 1B IT (Q4_K_M, ~769 MB) — natural phrasing and clear STEM reading.
    Gemma3_1B,
    /// Qwen2.5 1.5B Instruct (Q4_K_M, ~1.04 GB) — highest accuracy for dense proofs & equations.
    Qwen25_1_5B,
}

impl LlmModelId {
    pub const ALL: [LlmModelId; 5] = [
        LlmModelId::Qwen3_0_6B,
        LlmModelId::SmolLM2_360M,
        LlmModelId::Qwen25_0_5B,
        LlmModelId::Gemma3_1B,
        LlmModelId::Qwen25_1_5B,
    ];

    pub fn id(self) -> &'static str {
        match self {
            LlmModelId::Qwen3_0_6B => "qwen3-0.6b",
            LlmModelId::SmolLM2_360M => "smollm2-360m",
            LlmModelId::Qwen25_0_5B => "qwen2.5-0.5b",
            LlmModelId::Gemma3_1B => "gemma-3-1b",
            LlmModelId::Qwen25_1_5B => "qwen2.5-1.5b",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "qwen3-0.6b" | "qwen3" => Some(LlmModelId::Qwen3_0_6B),
            "smollm2-360m" | "smollm2" | "smollm" => Some(LlmModelId::SmolLM2_360M),
            "qwen2.5-0.5b" | "qwen25-0.5b" => Some(LlmModelId::Qwen25_0_5B),
            "gemma-3-1b" | "gemma3-1b" | "gemma3" => Some(LlmModelId::Gemma3_1B),
            "qwen2.5-1.5b" | "qwen25-1.5b" => Some(LlmModelId::Qwen25_1_5B),
            _ => None,
        }
    }

    pub fn spec(self) -> &'static LlmModelSpec {
        LLM_MODELS.iter().find(|m| m.id == self).unwrap()
    }
}

/// Catalog metadata for one CPU-quantized GGUF model.
#[derive(Clone, Copy, Debug)]
pub struct LlmModelSpec {
    pub id: LlmModelId,
    pub name: &'static str,
    pub summary: &'static str,
    pub what_to_know: &'static str,
    pub architecture: &'static str,
    pub quantization: &'static str,
    pub license: &'static str,
    pub source: &'static str,
    pub filename: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    pub min_ram_gb: u32,
    pub rec_ram_gb: u32,
    pub cpu_speed_note: &'static str,
    /// Append `/no_think` for hybrid-reasoning Qwen3 models so they output spoken text immediately.
    pub disable_thinking: bool,
}

impl LlmModelSpec {
    pub fn disk_mb(&self) -> u64 {
        self.bytes.div_ceil(1024 * 1024) + 45 // model + llama-server binary
    }

    pub fn is_present_in(&self, voices_dir: &Path) -> bool {
        llm_model_path(voices_dir, self.id).is_file()
    }
}

pub const LLM_MODELS: &[LlmModelSpec] = &[
    LlmModelSpec {
        id: LlmModelId::Qwen3_0_6B,
        name: "Qwen3 0.6B (Recommended · Fast CPU)",
        summary: "Best balance of speed, tiny download (~378 MB), and accurate math/symbol phrasing on ordinary laptop CPUs.",
        what_to_know: "Runs in non-thinking mode via llama.cpp so equations rewrite in ~0.7–1.5s on a 4–8 core CPU. Only invoked on sentences containing math, symbols, or scientific notation — plain prose bypasses the LLM completely.",
        architecture: "Qwen3 0.6B Dense Transformer (GGUF via llama.cpp)",
        quantization: "Q4_K_M (4-bit)",
        license: "Apache-2.0",
        source: "unsloth/Qwen3-0.6B-GGUF (Hugging Face)",
        filename: "Qwen3-0.6B-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf",
        bytes: 396_705_472,
        sha256: "ac2d97712095a558e31573f62f466a3f9d93990898b0ec79d7c974c1780d524a",
        min_ram_gb: 2,
        rec_ram_gb: 4,
        cpu_speed_note: "~0.7–1.5s / equation",
        disable_thinking: true,
    },
    LlmModelSpec {
        id: LlmModelId::SmolLM2_360M,
        name: "SmolLM2 360M (Ultra-Light CPU)",
        summary: "Smallest download (~258 MB) and fastest CPU response for older or low-memory laptops.",
        what_to_know: "Rewrites common math, Greek letters, and units with minimal RAM (~500 MB). On deeply nested proofs, automatic guardrails fall back to k-pdf's deterministic math engine whenever needed.",
        architecture: "SmolLM2 360M Instruct (GGUF via llama.cpp)",
        quantization: "Q4_K_M (4-bit)",
        license: "Apache-2.0",
        source: "bartowski/SmolLM2-360M-Instruct-GGUF (Hugging Face)",
        filename: "SmolLM2-360M-Instruct-Q4_K_M.gguf",
        url: "https://huggingface.co/bartowski/SmolLM2-360M-Instruct-GGUF/resolve/main/SmolLM2-360M-Instruct-Q4_K_M.gguf",
        bytes: 270_590_880,
        sha256: "2fa3f013dcdd7b99f9b237717fa0b12d75bbb89984cc1274be1471a465bac9c2",
        min_ram_gb: 2,
        rec_ram_gb: 4,
        cpu_speed_note: "~0.4–0.9s / equation",
        disable_thinking: false,
    },
    LlmModelSpec {
        id: LlmModelId::Qwen25_0_5B,
        name: "Qwen2.5 0.5B Instruct (Compact CPU)",
        summary: "Proven lightweight (~469 MB) instruction model with crisp adherence to verbatim math-reading instructions.",
        what_to_know: "Fast and predictable on CPU (~700 MB RAM while active). Great alternative to Qwen3 0.6B if you prefer classic non-thinking instruction tuning.",
        architecture: "Qwen2.5 0.5B Instruct (GGUF via llama.cpp)",
        quantization: "Q4_K_M (4-bit)",
        license: "Apache-2.0",
        source: "Qwen/Qwen2.5-0.5B-Instruct-GGUF (Hugging Face)",
        filename: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf",
        bytes: 491_400_032,
        sha256: "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db",
        min_ram_gb: 2,
        rec_ram_gb: 4,
        cpu_speed_note: "~0.6–1.3s / equation",
        disable_thinking: false,
    },
    LlmModelSpec {
        id: LlmModelId::Gemma3_1B,
        name: "Gemma 3 1B IT (Natural Phrasing)",
        summary: "1B instruction model (~769 MB) with smooth, audiobook-like spoken phrasing for science and engineering papers.",
        what_to_know: "Produces very natural transitions for chemistry, physics, and algorithmic descriptions. Uses ~1.3 GB RAM while active and stays comfortably ahead of playback on 4+ CPU cores.",
        architecture: "Gemma 3 1B Instruct (GGUF via llama.cpp)",
        quantization: "Q4_K_M (4-bit)",
        license: "Gemma Terms of Use",
        source: "bartowski/google_gemma-3-1b-it-GGUF (Hugging Face)",
        filename: "google_gemma-3-1b-it-Q4_K_M.gguf",
        url: "https://huggingface.co/bartowski/google_gemma-3-1b-it-GGUF/resolve/main/google_gemma-3-1b-it-Q4_K_M.gguf",
        bytes: 806_058_496,
        sha256: "12bf0fff8815d5f73a3c9b586bd8fee8e7b248c935de70dec367679873d0f29d",
        min_ram_gb: 4,
        rec_ram_gb: 8,
        cpu_speed_note: "~1.2–2.5s / equation",
        disable_thinking: false,
    },
    LlmModelSpec {
        id: LlmModelId::Qwen25_1_5B,
        name: "Qwen2.5 1.5B Instruct (Highest Math Fidelity)",
        summary: "Strongest STEM & proof comprehension in the CPU catalog (~1.04 GB) for heavy research papers and complex equations.",
        what_to_know: "Best at disambiguating dense mathematical notation (e.g. set cardinality vs. absolute value vs. conditional probability). Needs ~1.8 GB RAM while active and a modern 6+ core CPU (or Apple Silicon).",
        architecture: "Qwen2.5 1.5B Instruct (GGUF via llama.cpp)",
        quantization: "Q4_K_M (4-bit)",
        license: "Apache-2.0",
        source: "Qwen/Qwen2.5-1.5B-Instruct-GGUF (Hugging Face)",
        filename: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_k_m.gguf",
        bytes: 1_117_320_736,
        sha256: "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e",
        min_ram_gb: 4,
        rec_ram_gb: 8,
        cpu_speed_note: "~1.8–3.5s / equation",
        disable_thinking: false,
    },
];

/// Evaluates whether a hybrid CPU LLM model fits comfortably on `hw`.
pub fn evaluate_llm_hardware(hw: &HardwareReport, spec: &LlmModelSpec) -> Compatibility {
    let total_ram_gb = hw.total_ram_mb as f64 / 1024.0;
    let mut notes = Vec::new();
    let mut status = CompatibilityStatus::Recommended;

    if let Some(free_mb) = hw.free_disk_mb
        && free_mb < spec.disk_mb() + 256
    {
        status = CompatibilityStatus::Insufficient;
        notes.push(format!(
            "Not enough free disk space (~{:.1} GB needed, {:.1} GB free).",
            spec.disk_mb() as f64 / 1024.0,
            free_mb as f64 / 1024.0
        ));
    }

    if hw.total_ram_mb > 0 {
        if total_ram_gb + 0.5 < spec.min_ram_gb as f64 {
            status = CompatibilityStatus::Insufficient;
            notes.push(format!(
                "Needs at least {} GB RAM alongside TTS (detected {:.1} GB).",
                spec.min_ram_gb, total_ram_gb
            ));
        } else if total_ram_gb + 0.5 < spec.rec_ram_gb as f64 {
            if status == CompatibilityStatus::Recommended {
                status = CompatibilityStatus::CanRunSlowly;
            }
            notes.push(format!(
                "Meets minimum RAM ({} GB), though {} GB+ is recommended when paired with a neural voice.",
                spec.min_ram_gb, spec.rec_ram_gb
            ));
        }
    }

    if hw.cpu_cores < 4 && status == CompatibilityStatus::Recommended {
        status = CompatibilityStatus::CanRunSlowly;
        notes.push(format!(
            "Detected {} CPU threads; equation rewrites may take a couple of extra seconds.",
            hw.cpu_cores
        ));
    }

    let headline = match status {
        CompatibilityStatus::Recommended => {
            notes.push(format!(
                "Runs comfortably on CPU ({} threads, {} {}) at ~{}. Plain prose bypasses the LLM completely.",
                hw.cpu_cores, hw.arch, hw.simd, spec.cpu_speed_note
            ));
            "Compatible — runs smoothly on your CPU".into()
        }
        CompatibilityStatus::CanRunSlowly => "Usable — may pause briefly on dense math pages".into(),
        CompatibilityStatus::Insufficient => "Insufficient RAM or disk space for this model".into(),
    };
    Compatibility { status, headline, notes }
}

// ---------------------------------------------------------------------------
// Paths, discovery, and one-click llama.cpp + GGUF installation
// ---------------------------------------------------------------------------

pub fn llm_dir(voices_dir: &Path) -> PathBuf {
    voices_dir.join("llm")
}

pub fn llm_model_path(voices_dir: &Path, id: LlmModelId) -> PathBuf {
    llm_dir(voices_dir).join(id.spec().filename)
}

pub fn llama_cpp_dir(voices_dir: &Path) -> PathBuf {
    llm_dir(voices_dir).join("llama-cpp")
}

/// Finds the first directory containing the downloaded `.gguf` file for `id`.
pub fn find_llm_model(id: LlmModelId, custom_dir: Option<&Path>) -> Option<PathBuf> {
    voice_dirs_with(custom_dir)
        .into_iter()
        .find(|d| id.spec().is_present_in(d))
}

/// Locates an installed `llama-server` executable (either managed inside
/// `<voices_dir>/llm/llama-cpp/` or available on the user's `PATH`).
pub fn find_llama_server(custom_dir: Option<&Path>) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    for dir in voice_dirs_with(custom_dir) {
        let root = llama_cpp_dir(&dir);
        if let Some(found) = find_binary_recursive(&root, bin_name, 3) {
            return Some(found);
        }
    }
    find_on_path(bin_name)
}

/// True when Hybrid AI mode has everything it needs to run immediately.
pub fn is_hybrid_ready(id: LlmModelId, custom_dir: Option<&Path>, custom_endpoint: &str) -> bool {
    if !custom_endpoint.trim().is_empty() {
        return true;
    }
    find_llama_server(custom_dir).is_some() && find_llm_model(id, custom_dir).is_some()
}

/// Progress update reported while installing `llama.cpp` and downloading a GGUF model.
#[derive(Clone, Debug)]
pub struct LlmInstallProgress {
    pub stage: String,
    pub downloaded: u64,
    pub total: u64,
    pub verifying: bool,
}

/// Installs the official prebuilt `llama-server` binary (if not already present)
/// and downloads + SHA-256-verifies the selected GGUF model into `target_dir/llm/`.
pub fn install_hybrid_llm(
    target_dir: &Path,
    id: LlmModelId,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(LlmInstallProgress),
) -> Result<PathBuf, String> {
    let spec = id.spec();
    let dir = llm_dir(target_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;

    // Step 1: Ensure `llama-server` is available (reuse existing or fetch official prebuilt).
    if find_llama_server(Some(target_dir)).is_none() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled.".into());
        }
        on_progress(LlmInstallProgress {
            stage: "Checking latest llama.cpp CPU runtime release…".into(),
            downloaded: 0,
            total: 1,
            verifying: false,
        });
        let (asset_name, asset_url, asset_size) = fetch_latest_llama_cpp_asset()?;
        let archive_part = dir.join(format!("{asset_name}.part"));
        let _ = std::fs::remove_file(&archive_part);

        let stage_label = format!("Downloading llama.cpp runtime ({asset_name})…");
        download_url_with_progress(&asset_url, &archive_part, asset_size, cancel, |got, tot| {
            on_progress(LlmInstallProgress {
                stage: stage_label.clone(),
                downloaded: got,
                total: tot.max(1),
                verifying: false,
            });
        })?;

        on_progress(LlmInstallProgress {
            stage: "Extracting llama.cpp runtime…".into(),
            downloaded: asset_size,
            total: asset_size.max(1),
            verifying: true,
        });

        let dest_bin_dir = llama_cpp_dir(target_dir);
        let _ = std::fs::remove_dir_all(&dest_bin_dir);
        std::fs::create_dir_all(&dest_bin_dir)
            .map_err(|e| format!("Could not create {}: {e}", dest_bin_dir.display()))?;
        extract_archive(&archive_part, &dest_bin_dir)?;
        let _ = std::fs::remove_file(&archive_part);

        if find_llama_server(Some(target_dir)).is_none() {
            return Err(format!(
                "Extracted {asset_name}, but could not locate llama-server inside {}.",
                dest_bin_dir.display()
            ));
        }
    }

    // Step 2: Download + SHA-256 verify the GGUF model.
    let model_dest = llm_model_path(target_dir, id);
    if model_dest.is_file() && verify_file_sha256(&model_dest, spec.sha256).is_ok() {
        return Ok(model_dest);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("Download cancelled.".into());
    }

    let mut part_os = model_dest.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);
    let _ = std::fs::remove_file(&part);

    let stage_label = format!("Downloading {}…", spec.filename);
    download_url_with_progress(spec.url, &part, spec.bytes, cancel, |got, tot| {
        on_progress(LlmInstallProgress {
            stage: stage_label.clone(),
            downloaded: got,
            total: tot.max(1),
            verifying: false,
        });
    })?;

    on_progress(LlmInstallProgress {
        stage: format!("Verifying SHA-256 for {}…", spec.filename),
        downloaded: spec.bytes,
        total: spec.bytes,
        verifying: true,
    });
    if let Err(e) = verify_file_sha256(&part, spec.sha256) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &model_dest)
        .map_err(|e| format!("Could not save {}: {e}", model_dest.display()))?;
    Ok(model_dest)
}

/// Removes a downloaded GGUF model file from `voices_dir/llm/`.
pub fn remove_llm_model(voices_dir: &Path, id: LlmModelId) -> Result<(), String> {
    let path = llm_model_path(voices_dir, id);
    if path.is_file() {
        std::fs::remove_file(&path).map_err(|e| format!("Could not remove {}: {e}", path.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Managed llama-server process + OpenAI /v1/chat/completions client
// ---------------------------------------------------------------------------

struct ManagedLlmServer {
    child: Child,
}

impl Drop for ManagedLlmServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Active Hybrid AI rewriter backed by a managed local `llama-server` (or an
/// external OpenAI-compatible `/v1/chat/completions` endpoint).
pub struct LlmRewriter {
    endpoint: String,
    model_id: LlmModelId,
    disable_thinking: bool,
    _managed: Option<ManagedLlmServer>,
}

impl LlmRewriter {
    /// Connects to `custom_endpoint` if non-empty, or launches a managed local
    /// `llama-server` for `model_id` on an ephemeral localhost port.
    pub fn start(
        model_id: LlmModelId,
        custom_dir: Option<&Path>,
        custom_endpoint: &str,
        stop: &AtomicBool,
    ) -> Result<Self, String> {
        let spec = model_id.spec();
        let ep = custom_endpoint.trim().trim_end_matches('/');
        if !ep.is_empty() {
            parse_http_url(ep)?;
            return Ok(LlmRewriter {
                endpoint: ep.to_string(),
                model_id,
                disable_thinking: spec.disable_thinking,
                _managed: None,
            });
        }

        let server_bin = find_llama_server(custom_dir).ok_or_else(|| {
            "llama.cpp runtime (llama-server) is not installed yet. Open Read Aloud Settings → Math & AI Reader to install it.".to_string()
        })?;
        let model_dir = find_llm_model(model_id, custom_dir).ok_or_else(|| {
            format!(
                "{} is not downloaded yet. Open Read Aloud Settings → Math & AI Reader to download it.",
                spec.name
            )
        })?;
        let model_path = llm_model_path(&model_dir, model_id);

        let port = pick_free_local_port()?;
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get().clamp(2, 8));

        let mut cmd = super::espeak::silent_command(&server_bin);
        cmd.args([
            "-m",
            &model_path.to_string_lossy(),
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--ctx-size",
            "1024",
            "--threads",
            &threads.to_string(),
            "--no-webui",
            "--log-disable",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

        if let Some(bin_dir) = server_bin.parent() {
            cmd.current_dir(bin_dir);
            #[cfg(target_os = "linux")]
            {
                let prev = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
                let joined = if prev.is_empty() {
                    bin_dir.display().to_string()
                } else {
                    format!("{}:{prev}", bin_dir.display())
                };
                cmd.env("LD_LIBRARY_PATH", joined);
            }
            #[cfg(target_os = "macos")]
            {
                let prev = std::env::var("DYLD_LIBRARY_PATH").unwrap_or_default();
                let joined = if prev.is_empty() {
                    bin_dir.display().to_string()
                } else {
                    format!("{}:{prev}", bin_dir.display())
                };
                cmd.env("DYLD_LIBRARY_PATH", joined);
            }
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not launch {}: {e}", server_bin.display()))?;

        let endpoint = format!("http://127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Cancelled.".into());
            }
            if let Ok(Some(st)) = child.try_wait() {
                return Err(format!("llama-server exited early ({st}) while loading {}.", spec.filename));
            }
            if check_server_healthy(&endpoint) {
                return Ok(LlmRewriter {
                    endpoint,
                    model_id,
                    disable_thinking: spec.disable_thinking,
                    _managed: Some(ManagedLlmServer { child }),
                });
            }
            std::thread::sleep(Duration::from_millis(150));
        }

        let _ = child.kill();
        let _ = child.wait();
        Err(format!("Timed out waiting for llama-server to load {}.", spec.filename))
    }

    pub fn model_id(&self) -> LlmModelId {
        self.model_id
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Rewrites a math/symbol-containing sentence (`raw_target`) into natural
    /// human-spoken English. Returns `deterministic_fallback` if the server fails,
    /// times out, or fails any faithfulness guardrail.
    pub fn rewrite(
        &self,
        raw_target: &str,
        deterministic_fallback: &str,
        prev_context: Option<&str>,
        stop: &AtomicBool,
    ) -> String {
        if stop.load(Ordering::SeqCst) || raw_target.trim().is_empty() {
            return deterministic_fallback.to_string();
        }
        match self.call_chat(raw_target, prev_context) {
            Ok(candidate) => validate_rewritten_speech(raw_target, deterministic_fallback, &candidate)
                .unwrap_or_else(|| deterministic_fallback.to_string()),
            Err(_) => deterministic_fallback.to_string(),
        }
    }

    fn call_chat(&self, raw_target: &str, prev_context: Option<&str>) -> Result<String, String> {
        let url = chat_completions_url(&self.endpoint);
        let parsed = parse_http_url(&url)?;

        let system = "You are a verbatim text-to-speech normalizer for technical and scientific documents. \
Rewrite ONLY the TARGET text into natural spoken English as a university professor would read it aloud. \
Rules: \
1. Speak every mathematical symbol, Greek letter, superscript (^{...}), subscript (_{...}), equation, scientific notation, and unit in plain English words. \
2. When an acronym is introduced in parentheses right after its expansion (e.g. 'machine learning (ML)'), read it naturally in the flow as 'machine learning, or ML,'. \
3. Keep every variable name, number, sign, and inequality accurate. \
4. NEVER answer questions, NEVER solve problems, NEVER explain or add commentary, NEVER output quotes or labels. \
5. Output ONLY the single spoken version of TARGET and nothing else.";

        let mut user = String::new();
        if let Some(ctx) = prev_context.filter(|c| !c.trim().is_empty()) {
            let clip: String = ctx.chars().take(180).collect();
            user.push_str("CONTEXT (do not read): ");
            user.push_str(clip.trim());
            user.push('\n');
        }
        user.push_str("TARGET: ");
        user.push_str(raw_target.trim());
        if self.disable_thinking {
            user.push_str("\n/no_think");
        }

        let body = format!(
            "{{\"model\":{},\"temperature\":0.0,\"max_tokens\":220,\"stream\":false,\"messages\":[{{\"role\":\"system\",\"content\":{}}},{{\"role\":\"user\",\"content\":{}}}]}}",
            json_quote(self.model_id.id()),
            json_quote(system),
            json_quote(&user),
        );

        let mut stream = connect_http(&parsed, Duration::from_secs(3))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(12)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            parsed.path,
            parsed.host_header(),
            body.len(),
            body,
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("Failed sending LLM request: {e}"))?;
        let _ = stream.flush();

        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("Failed reading LLM response: {e}"))?;

        let (status, headers, payload) = parse_http_response(&raw)?;
        if !(200..300).contains(&status) {
            return Err(format!("LLM server returned HTTP {status}"));
        }
        let decoded = if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            decode_chunked(payload)?
        } else {
            payload.to_vec()
        };
        let json = String::from_utf8_lossy(&decoded);
        extract_chat_content(&json).ok_or_else(|| "Could not parse assistant content from LLM response".into())
    }
}

/// Validates and sanitizes an LLM-rewritten sentence against strict faithfulness
/// guardrails. Returns `None` if the candidate looks like assistant chatter,
/// question answering, truncation, length blowup, or left raw math symbols behind.
pub fn validate_rewritten_speech(raw: &str, deterministic: &str, candidate: &str) -> Option<String> {
    let mut s = crate::read_math::normalize_math_unicode(&strip_think_blocks(candidate))
        .trim()
        .to_string();
    // Collapse newlines into single spaces.
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    // Strip accidental outer quotes or `"TARGET:"` / `"Spoken:"` labels.
    for prefix in ["TARGET:", "Target:", "Spoken:", "SPOKEN:", "Output:", "OUTPUT:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
        }
    }
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        s = s[1..s.len() - 1].trim().to_string();
    }
    if s.is_empty() {
        return None;
    }

    let lower = s.to_ascii_lowercase();
    const CHATTER: &[&str] = &[
        "sure,",
        "sure!",
        "here is ",
        "here's ",
        "certainly",
        "of course",
        "as an ai",
        "i can help",
        "to solve this",
        "the answer is",
        "this means that",
        "in plain english",
    ];
    if CHATTER.iter().any(|p| lower.starts_with(p)) {
        return None;
    }

    // Guard against answering a question instead of reading it aloud.
    if raw.trim_end().ends_with('?') && !s.ends_with('?') && s.len() > deterministic.len() + 30 {
        return None;
    }

    // Guard against wild truncation or hallucinated expansion.
    let det_len = deterministic.chars().count().max(1);
    let cand_len = s.chars().count();
    if det_len >= 12 && (cand_len * 100 < det_len * 40 || cand_len * 100 > det_len * 280) {
        return None;
    }

    // Reject outputs that still contain unexpanded math/LaTeX markup.
    if s.contains("^{")
        || s.contains("_{")
        || s.chars().any(|c| {
            matches!(
                c,
                '∑' | '∏' | '∫' | '∈' | '∉' | '≠' | '≤' | '≥' | '∞' | '∅' | '∀' | '∃' | '→' | '⇒' | '⇔' | '√' | '\u{0338}'
            ) || (0x0370..=0x03FF).contains(&(c as u32))
        })
    {
        return None;
    }

    Some(s)
}

fn strip_think_blocks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start..].find("</think>") {
            rest = &rest[start + end + "</think>".len()..];
        } else {
            // Unclosed think block — discard remainder.
            return out;
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Release asset lookup, archive extraction, and minimal HTTP/JSON helpers
// ---------------------------------------------------------------------------

fn fetch_latest_llama_cpp_asset() -> Result<(String, String, u64), String> {
    let url = "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10";
    let output = super::espeak::silent_command("curl")
        .args(["-fsSL", "-H", "User-Agent: k-pdf", url])
        .output()
        .map_err(|e| format!("Could not run curl to query llama.cpp releases: {e}"))?;
    if !output.status.success() {
        return Err(format!("Failed to fetch llama.cpp release list (exit {}).", output.status));
    }
    let body = String::from_utf8_lossy(&output.stdout);
    let suffix = platform_llama_asset_suffix()?;
    parse_llama_cpp_release_asset(&body, suffix).ok_or_else(|| {
        format!("Could not find a prebuilt llama.cpp archive matching '{suffix}' in recent releases.")
    })
}

fn platform_llama_asset_suffix() -> Result<&'static str, String> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Ok("bin-ubuntu-x64.tar.gz");
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Ok("bin-ubuntu-arm64.tar.gz");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Ok("bin-macos-arm64.tar.gz");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return Ok("bin-macos-x64.tar.gz");
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Ok("bin-win-cpu-x64.zip");
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    return Ok("bin-win-cpu-arm64.zip");
    #[allow(unreachable_code)]
    Err(format!(
        "No automatic llama.cpp binary download is configured for {}/{}. Install llama-server manually on PATH or set a local endpoint URL.",
        std::env::consts::OS,
        std::env::consts::ARCH
    ))
}

fn parse_llama_cpp_release_asset(json: &str, suffix: &str) -> Option<(String, String, u64)> {
    // Scan `"browser_download_url": "https://...<suffix>"` entries in order (newest release first).
    let needle = "\"browser_download_url\"";
    let mut pos = 0;
    while let Some(rel) = json[pos..].find(needle) {
        let after = pos + rel + needle.len();
        if let Some((url, next_pos)) = parse_json_string_after_colon(&json[after..]) {
            if url.ends_with(suffix) {
                let name = url.rsplit('/').next().unwrap_or(suffix).to_string();
                // Look slightly backwards for `"size": <bytes>` within the same asset object.
                let window_start = after.saturating_sub(500);
                let size = extract_last_json_u64(&json[window_start..after], "\"size\"").unwrap_or(25 * 1024 * 1024);
                return Some((name, url, size));
            }
            pos = after + next_pos;
        } else {
            pos = after;
        }
    }
    None
}

fn download_url_with_progress(
    url: &str,
    part: &Path,
    expected_bytes: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let dest_str = part.to_string_lossy().into_owned();
    let mut child = super::espeak::silent_command("curl")
        .args(["-fL", "--silent", "--show-error", "-o", &dest_str, url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            super::espeak::silent_command("wget")
                .args(["-q", "-O", &dest_str, url])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        })
        .map_err(|e| format!("Could not launch curl or wget to download {url}: {e}"))?;

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(part);
            return Err("Download cancelled.".into());
        }
        let got = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        on_progress(got, expected_bytes.max(got));
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => {
                let _ = std::fs::remove_file(part);
                return Err(format!("Download failed (exit {st})."));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                let _ = std::fs::remove_file(part);
                return Err(format!("Download failed: {e}"));
            }
        }
    }
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let status = if name.ends_with(".zip") {
        if cfg!(windows) {
            super::espeak::silent_command("tar")
                .args(["-xf", &archive.to_string_lossy(), "-C", &dest.to_string_lossy()])
                .status()
                .or_else(|_| {
                    super::espeak::silent_command("powershell")
                        .args([
                            "-NoProfile",
                            "-Command",
                            &format!(
                                "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                                archive.display(),
                                dest.display()
                            ),
                        ])
                        .status()
                })
        } else {
            super::espeak::silent_command("unzip")
                .args(["-q", "-o", &archive.to_string_lossy(), "-d", &dest.to_string_lossy()])
                .status()
        }
    } else {
        super::espeak::silent_command("tar")
            .args(["-xzf", &archive.to_string_lossy(), "-C", &dest.to_string_lossy()])
            .status()
    }
    .map_err(|e| format!("Could not extract {}: {e}", archive.display()))?;

    if !status.success() {
        return Err(format!("Failed extracting {} (exit {status}).", archive.display()));
    }
    Ok(())
}

fn find_binary_recursive(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_binary_recursive(&p, name, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn pick_free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Could not allocate local port for llama-server: {e}"))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| format!("Could not inspect local port: {e}"))
}

fn check_server_healthy(endpoint: &str) -> bool {
    let Ok(parsed) = parse_http_url(&format!("{endpoint}/health")) else {
        return false;
    };
    let Ok(mut stream) = connect_http(&parsed, Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        parsed.path,
        parsed.host_header()
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            let line = String::from_utf8_lossy(&buf[..n]);
            line.starts_with("HTTP/1.1 200") || line.starts_with("HTTP/1.0 200")
        }
        _ => false,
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

fn chat_completions_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/v1/chat/completions") {
        b.to_string()
    } else if b.ends_with("/v1") {
        format!("{b}/chat/completions")
    } else {
        format!("{b}/v1/chat/completions")
    }
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("Local LLM endpoint must start with http:// (got {url})"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err(format!("Missing host in endpoint URL: {url}"));
    }
    let (host, port) = if let Some(colon) = host_port.rfind(':') {
        let p = host_port[colon + 1..]
            .parse::<u16>()
            .map_err(|_| format!("Invalid port in endpoint URL: {url}"))?;
        (&host_port[..colon], p)
    } else {
        (host_port, 80)
    };
    Ok(ParsedUrl {
        host: host.to_string(),
        port,
        path: path.to_string(),
    })
}

fn connect_http(url: &ParsedUrl, timeout: Duration) -> Result<TcpStream, String> {
    let addr_str = format!("{}:{}", url.host, url.port);
    let mut addrs = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("Could not resolve {addr_str}: {e}"))?;
    let addr = addrs.next().ok_or_else(|| format!("No address for {addr_str}"))?;
    TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("Could not connect to http://{addr_str}: {e}"))
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String, &[u8]), String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response from local LLM server".to_string())?;
    let header_text = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let status_line = header_text.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("Invalid HTTP status line: {status_line}"))?;
    Ok((status, header_text, &raw[sep + 4..]))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = std::str::from_utf8(&data[..crlf])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let len = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("Invalid HTTP chunk length: {size_str:?}"))?;
        data = &data[crlf + 2..];
        if len == 0 {
            break;
        }
        if data.len() < len {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..len]);
        data = &data[len..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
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

/// Extracts `choices[0].message.content` from an OpenAI `/v1/chat/completions` JSON body.
fn extract_chat_content(json: &str) -> Option<String> {
    let choices = json.find("\"choices\"").unwrap_or(0);
    let sub = &json[choices..];
    let msg = sub.find("\"message\"").unwrap_or(0);
    let sub = &sub[msg..];
    let key = sub.find("\"content\"")?;
    let (val, _) = parse_json_string_after_colon(&sub[key + "\"content\"".len()..])?;
    Some(val)
}

fn parse_json_string_after_colon(s: &str) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((out, i + 1));
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'u' if i + 4 < bytes.len() => {
                    if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 5])
                        && let Ok(cp) = u32::from_str_radix(hex, 16)
                        && let Some(ch) = char::from_u32(cp)
                    {
                        out.push(ch);
                    }
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn extract_last_json_u64(window: &str, key: &str) -> Option<u64> {
    let idx = window.rfind(key)?;
    let rest = window[idx + key.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_catalog_ids_and_digests_are_valid() {
        assert_eq!(MathSpeechEngine::default(), MathSpeechEngine::Deterministic);
        assert_eq!(MathSpeechEngine::from_id("deterministic"), Some(MathSpeechEngine::Deterministic));
        assert_eq!(MathSpeechEngine::from_id("hybrid-llm"), Some(MathSpeechEngine::HybridLlm));
        for id in LlmModelId::ALL {
            assert_eq!(LlmModelId::from_id(id.id()), Some(id));
            let spec = id.spec();
            assert_eq!(spec.sha256.len(), 64, "bad sha256 len for {}", spec.filename);
            assert!(
                spec.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "non-hex sha256 for {}",
                spec.filename
            );
            assert!(spec.url.starts_with("https://huggingface.co/"));
        }
    }

    #[test]
    fn parses_chat_completion_and_validates_guardrails() {
        let json = r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"<think>check</think>\n\"Let E-s be the set of all edges u, v in E that are short.\""}}]}"#;
        let extracted = extract_chat_content(json).unwrap();
        let det = "Let E superscript s equals the set of all u, v in E, such that u, v is short.";
        let raw = "Let E^{s} = {(u, v) ∈ E | (u, v) is short}.";
        let ok = validate_rewritten_speech(raw, det, &extracted).unwrap();
        assert_eq!(ok, "Let E-s be the set of all edges u, v in E that are short.");

        // Reject assistant chatter, unexpanded symbols, and question-answering hijacks.
        assert!(validate_rewritten_speech(raw, det, "Sure, here is how a human would read it: ...").is_none());
        assert!(validate_rewritten_speech(raw, det, "Let E^{s} equals the set of u, v ∈ E.").is_none());
        assert!(
            validate_rewritten_speech(
                "What is the asymptotic worst-case time complexity?",
                "What is the asymptotic worst-case time complexity?",
                "The asymptotic worst-case time complexity of Dijkstra's algorithm with a binary heap is O((V+E) log V) because each vertex is extracted once."
            )
            .is_none()
        );
    }

    #[test]
    fn parses_llama_cpp_release_asset_for_platform() {
        let sample = r#"[{"tag_name":"v1.3.0","assets":[]},{"tag_name":"b13876","assets":[{"name":"llama-b13876-bin-ubuntu-x64.tar.gz","size":24930494,"browser_download_url":"https://github.com/ggml-org/llama.cpp/releases/download/b13876/llama-b13876-bin-ubuntu-x64.tar.gz"}]}]"#;
        let (name, url, size) = parse_llama_cpp_release_asset(sample, "bin-ubuntu-x64.tar.gz").unwrap();
        assert_eq!(name, "llama-b13876-bin-ubuntu-x64.tar.gz");
        assert!(url.ends_with("llama-b13876-bin-ubuntu-x64.tar.gz"));
        assert_eq!(size, 24_930_494);
    }
}
