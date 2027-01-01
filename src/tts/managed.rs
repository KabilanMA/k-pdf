//! Managed automatic setup and lifecycle management for heavy Python/PyTorch/GGUF
//! TTS models (Chatterbox, Orpheus 3B, F5-TTS, Sesame CSM-1B).
//!
//! Instead of asking users to clone repos, install packages, and start a
//! separate server by hand:
//! 1. [`setup_runtime`] creates an isolated virtual environment inside
//!    `<voices_dir>/runtimes/<model-id>/venv`, installs hardware-matched
//!    dependencies (CUDA / ROCm / Apple Metal / lightweight CPU wheels), and
//!    writes a self-contained stdlib HTTP/1.1 `server.py`.
//! 2. [`ManagedServer::spawn_and_wait`] starts that server automatically on
//!    localhost when the user presses Play (and only if nothing is already
//!    listening on that port).
//! 3. Dropping [`ManagedServer`] cleanly terminates the child process so RAM
//!    and VRAM are freed as soon as Read Aloud closes or switches models.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::catalog::{VoiceBackend, VoiceModelId};
use super::hardware::HardwareReport;
use super::remote::probe_server;

/// Live progress update emitted during [`setup_runtime`].
#[derive(Clone, Debug)]
pub struct SetupProgress {
    pub step_index: usize,
    pub step_count: usize,
    pub stage: String,
    pub detail: String,
}

/// Directory holding a managed model's isolated venv, `server.py`, and `.ready` marker.
pub fn runtime_dir(voices_dir: &Path, id: VoiceModelId) -> PathBuf {
    voices_dir.join("runtimes").join(id.id())
}

/// Path to the isolated venv's Python executable.
pub fn venv_python(rt_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        rt_dir.join("venv").join("Scripts").join("python.exe")
    }
    #[cfg(not(windows))]
    {
        rt_dir.join("venv").join("bin").join("python")
    }
}

/// True when `id`'s managed runtime has been fully installed in `voices_dir`.
pub fn is_runtime_installed(voices_dir: &Path, id: VoiceModelId) -> bool {
    let rt = runtime_dir(voices_dir, id);
    rt.join(".ready").is_file() && rt.join("server.py").is_file() && venv_python(&rt).is_file()
}

/// Finds the first voices directory containing an installed managed runtime for `id`.
pub fn find_managed_runtime(id: VoiceModelId, custom_dir: Option<&Path>) -> Option<PathBuf> {
    if !id.is_local_server() {
        return None;
    }
    super::catalog::voice_dirs_with(custom_dir)
        .into_iter()
        .find(|d| is_runtime_installed(d, id))
}

/// Deletes `<voices_dir>/runtimes/<id>/` to reclaim disk space.
pub fn remove_runtime(voices_dir: &Path, id: VoiceModelId) -> Result<(), String> {
    let rt = runtime_dir(voices_dir, id);
    if rt.exists() {
        std::fs::remove_dir_all(&rt)
            .map_err(|e| format!("Could not remove {}: {e}", rt.display()))?;
    }
    Ok(())
}

/// Detected acceleration flavor used to pick the right PyTorch / llama-cpp wheels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccelKind {
    Cuda,
    Rocm,
    AppleMetal,
    Cpu,
}

fn detect_accel(hw: &HardwareReport) -> AccelKind {
    for g in &hw.gpus {
        if g.unified_memory {
            return AccelKind::AppleMetal;
        }
        let lower = g.name.to_ascii_lowercase();
        if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("rtx") || lower.contains("quadro") || lower.contains("tesla") || lower.contains("a100") || lower.contains("h100") || lower.contains("h200") {
            return AccelKind::Cuda;
        }
        if lower.contains("amd") || lower.contains("radeon") {
            return AccelKind::Rocm;
        }
    }
    AccelKind::Cpu
}

/// Automatically creates an isolated Python virtual environment, installs the
/// hardware-matched packages for `id`, and writes `server.py`.
pub fn setup_runtime<F>(
    voices_dir: &Path,
    id: VoiceModelId,
    hw: &HardwareReport,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(SetupProgress),
{
    if !id.is_local_server() {
        return Err(format!("{} runs natively in Rust and does not need a Python runtime.", id.spec().name));
    }

    let python_host = find_host_python().ok_or_else(|| {
        "Python 3 (3.10–3.12) was not found on PATH. Install Python 3 (or `uv`) and click Auto-install again.".to_string()
    })?;
    let uv_bin = find_uv();
    let accel = detect_accel(hw);
    let rt = runtime_dir(voices_dir, id);
    let venv_dir = rt.join("venv");
    let step_count = 4usize;

    let accel_label = match accel {
        AccelKind::Cuda => "NVIDIA CUDA GPU",
        AccelKind::Rocm => "AMD ROCm GPU",
        AccelKind::AppleMetal => "Apple Silicon Metal",
        AccelKind::Cpu => "CPU (lightweight wheels)",
    };

    // Clean any stale `.ready` marker before re-installing.
    let _ = std::fs::remove_file(rt.join(".ready"));
    std::fs::create_dir_all(&rt)
        .map_err(|e| format!("Could not create {}: {e}", rt.display()))?;

    // Step 1: Create isolated virtual environment.
    on_progress(SetupProgress {
        step_index: 0,
        step_count,
        stage: format!("Creating isolated Python environment ({accel_label})…"),
        detail: venv_dir.display().to_string(),
    });
    if !venv_python(&rt).is_file() {
        if let Some(uv) = &uv_bin {
            run_logged(
                uv,
                &["venv", "--python", &python_host, &venv_dir.to_string_lossy()],
                cancel,
                |line| {
                    on_progress(SetupProgress {
                        step_index: 0,
                        step_count,
                        stage: format!("Creating isolated Python environment ({accel_label})…"),
                        detail: line,
                    });
                },
            )?;
        } else {
            run_logged(
                &python_host,
                &["-m", "venv", &venv_dir.to_string_lossy()],
                cancel,
                |line| {
                    on_progress(SetupProgress {
                        step_index: 0,
                        step_count,
                        stage: format!("Creating isolated Python environment ({accel_label})…"),
                        detail: line,
                    });
                },
            )?;
        }
    }
    let py = venv_python(&rt);
    if !py.is_file() {
        return Err(format!("Virtual environment created, but {} was not found.", py.display()));
    }

    // Helper to install packages into the isolated venv (prefers `uv pip` for speed).
    let mut pip_install = |step_idx: usize, stage: &str, pkgs: &[&str], extra_args: &[&str]| -> Result<(), String> {
        on_progress(SetupProgress {
            step_index: step_idx,
            step_count,
            stage: stage.to_string(),
            detail: pkgs.join(" "),
        });
        let py_str = py.to_string_lossy().into_owned();
        if let Some(uv) = &uv_bin {
            let mut args: Vec<&str> = vec!["pip", "install", "--python", &py_str];
            args.extend_from_slice(extra_args);
            args.extend_from_slice(pkgs);
            run_logged(uv, &args, cancel, |line| {
                on_progress(SetupProgress {
                    step_index: step_idx,
                    step_count,
                    stage: stage.to_string(),
                    detail: line,
                });
            })
        } else {
            let mut args: Vec<&str> = vec!["-m", "pip", "install", "--upgrade"];
            args.extend_from_slice(extra_args);
            args.extend_from_slice(pkgs);
            run_logged(&py_str, &args, cancel, |line| {
                on_progress(SetupProgress {
                    step_index: step_idx,
                    step_count,
                    stage: stage.to_string(),
                    detail: line,
                });
            })
        }
    };

    // Step 2: Install hardware-matched ML runtime (PyTorch or llama-cpp-python).
    match id {
        VoiceModelId::Orpheus3b => {
            let llama_index: Vec<&str> = match accel {
                AccelKind::Cuda => vec![
                    "--extra-index-url",
                    "https://abetlen.github.io/llama-cpp-python/whl/cu124",
                ],
                AccelKind::AppleMetal => vec![
                    "--extra-index-url",
                    "https://abetlen.github.io/llama-cpp-python/whl/metal",
                ],
                AccelKind::Cpu | AccelKind::Rocm => vec![
                    "--extra-index-url",
                    "https://abetlen.github.io/llama-cpp-python/whl/cpu",
                ],
            };
            pip_install(
                1,
                &format!("Installing llama-cpp-python ({accel_label})…"),
                &["llama-cpp-python", "numpy"],
                &llama_index,
            )?;
        }
        VoiceModelId::Chatterbox | VoiceModelId::F5Tts | VoiceModelId::SesameCsm => {
            let torch_args: Vec<&str> = match accel {
                AccelKind::Cuda => vec!["--index-url", "https://download.pytorch.org/whl/cu124"],
                AccelKind::Rocm => vec!["--index-url", "https://download.pytorch.org/whl/rocm6.2"],
                AccelKind::Cpu => vec!["--index-url", "https://download.pytorch.org/whl/cpu"],
                AccelKind::AppleMetal => vec![],
            };
            pip_install(
                1,
                &format!("Installing PyTorch ({accel_label})…"),
                &["torch", "torchaudio"],
                &torch_args,
            )?;
        }
        _ => unreachable!(),
    }

    // Step 3: Install the model's Python package.
    match id {
        VoiceModelId::Chatterbox => {
            pip_install(2, "Installing chatterbox-tts…", &["chatterbox-tts", "numpy"], &[])?;
        }
        VoiceModelId::Orpheus3b => {
            pip_install(2, "Installing orpheus-cpp…", &["orpheus-cpp"], &[])?;
        }
        VoiceModelId::F5Tts => {
            pip_install(2, "Installing f5-tts…", &["f5-tts", "soundfile", "numpy"], &[])?;
        }
        VoiceModelId::SesameCsm => {
            pip_install(
                2,
                "Installing Hugging Face transformers (CSM-1B)…",
                &["transformers>=4.52.1", "accelerate", "huggingface_hub", "numpy"],
                &[],
            )?;
        }
        _ => unreachable!(),
    }

    // Step 4: Write self-contained stdlib HTTP/1.1 wrapper `server.py` and `.ready` marker.
    on_progress(SetupProgress {
        step_index: 3,
        step_count,
        stage: "Writing local TTS server script…".into(),
        detail: rt.join("server.py").display().to_string(),
    });
    std::fs::write(rt.join("server.py"), server_script_for(id))
        .map_err(|e| format!("Could not write server.py: {e}"))?;
    std::fs::write(rt.join(".ready"), format!("model={}\naccel={accel:?}\n", id.id()))
        .map_err(|e| format!("Could not write .ready marker: {e}"))?;

    Ok(rt)
}

/// A running child TTS server managed automatically by `k-pdf`.
/// Terminated cleanly on [`Drop`] so no background process lingers after Read Aloud closes.
pub struct ManagedServer {
    child: Child,
    pub endpoint: String,
}

impl ManagedServer {
    /// Launches `<voices_dir>/runtimes/<id>/server.py` on `port` and waits until
    /// `/v1/models` (or `/health`) responds, or until `stop` is triggered.
    pub fn spawn_and_wait(
        voices_dir: &Path,
        id: VoiceModelId,
        port: u16,
        stop: &AtomicBool,
    ) -> Result<Self, String> {
        let rt = runtime_dir(voices_dir, id);
        let py = venv_python(&rt);
        let script = rt.join("server.py");
        if !py.is_file() || !script.is_file() {
            return Err(format!(
                "{} is not set up yet. Open Read Aloud voices and click \"Auto-install & set up\" first.",
                id.spec().name
            ));
        }

        let parent_pid = std::process::id().to_string();
        let port_str = port.to_string();
        let log_path = rt.join("server.log");
        let log_file = std::fs::File::create(&log_path)
            .map_err(|e| format!("Could not create {}: {e}", log_path.display()))?;
        let log_err = log_file
            .try_clone()
            .map_err(|e| format!("Could not clone log handle: {e}"))?;

        let mut child = super::espeak::silent_command(&py)
            .args([
                "-u",
                &script.to_string_lossy(),
                "--host",
                "127.0.0.1",
                "--port",
                &port_str,
                "--parent-pid",
                &parent_pid,
            ])
            .env("PYTHONUNBUFFERED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn()
            .map_err(|e| format!("Failed to start {} runtime ({}): {e}", id.spec().name, py.display()))?;

        let endpoint = format!("http://127.0.0.1:{port}");
        // First startup may download weights from Hugging Face or initialize PyTorch,
        // so allow up to 3 minutes while checking continuously for early exit or stop.
        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline {
            if stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Stopped while starting voice model.".into());
            }
            if let Ok(Some(status)) = child.try_wait() {
                let tail = read_log_tail(&log_path, 450);
                return Err(format!(
                    "{} runtime exited ({status}). {tail}",
                    id.spec().name
                ));
            }
            if probe_server(&endpoint).is_ok() {
                return Ok(ManagedServer { child, endpoint });
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let _ = child.kill();
        let _ = child.wait();
        let tail = read_log_tail(&log_path, 350);
        Err(format!(
            "Timed out waiting for {} runtime on {endpoint}. {tail}",
            id.spec().name
        ))
    }
}

impl Drop for ManagedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Extracts the TCP port from an endpoint URL (or returns the model's default port).
pub fn endpoint_port(id: VoiceModelId, endpoint: &str) -> u16 {
    let stripped = endpoint
        .trim()
        .strip_prefix("http://")
        .unwrap_or(endpoint.trim());
    let authority = stripped.split('/').next().unwrap_or("");
    if let Some((_, p)) = authority.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
        && port > 0
    {
        return port;
    }
    if let VoiceBackend::LocalServer { default_endpoint, .. } = id.spec().backend
        && let Some((_, p)) = default_endpoint.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return port;
    }
    8004
}

/// True if `endpoint` points to this local machine (`127.0.0.1` or `localhost`).
pub fn is_localhost_endpoint(endpoint: &str) -> bool {
    let stripped = endpoint
        .trim()
        .strip_prefix("http://")
        .unwrap_or(endpoint.trim());
    let host = stripped
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

fn find_host_python() -> Option<String> {
    let candidates: &[&str] = if cfg!(windows) {
        &["python", "python3", "py"]
    } else {
        &["python3", "python"]
    };
    for &bin in candidates {
        let ok = super::espeak::silent_command(bin)
            .args(["-c", "import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Some(bin.to_string());
        }
    }
    None
}

fn find_uv() -> Option<String> {
    let ok = super::espeak::silent_command("uv")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| "uv".to_string())
}

fn run_logged<F>(bin: &str, args: &[&str], cancel: &AtomicBool, mut on_line: F) -> Result<(), String>
where
    F: FnMut(String),
{
    let mut child = super::espeak::silent_command(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not run `{bin}`: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let last_err = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let err_buf = last_err.clone();

    let err_thread = std::thread::spawn(move || {
        if let Some(se) = stderr {
            for line in BufReader::new(se).lines().map_while(Result::ok) {
                let t = line.trim().to_string();
                if !t.is_empty() {
                    let mut g = err_buf.lock().unwrap_or_else(|e| e.into_inner());
                    g.push(t);
                    if g.len() > 8 {
                        g.remove(0);
                    }
                }
            }
        }
    });

    if let Some(so) = stdout {
        for line in BufReader::new(so).lines().map_while(Result::ok) {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = err_thread.join();
                return Err("Setup cancelled.".into());
            }
            let t = line.trim();
            if !t.is_empty() {
                on_line(t.to_string());
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for `{bin}`: {e}"))?;
    let _ = err_thread.join();

    if cancel.load(Ordering::Relaxed) {
        return Err("Setup cancelled.".into());
    }
    if !status.success() {
        let errs = last_err.lock().unwrap_or_else(|e| e.into_inner()).join(" | ");
        return Err(format!("`{bin} {}` failed ({status}): {errs}", args.join(" ")));
    }
    Ok(())
}

fn read_log_tail(path: &Path, max_chars: usize) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().rev().take(6).collect();
    let joined = lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
    if joined.chars().count() > max_chars {
        joined.chars().rev().take(max_chars).collect::<String>().chars().rev().collect()
    } else {
        joined
    }
}

/// Generates a self-contained Python stdlib HTTP/1.1 `/v1/audio/speech` server
/// tailored to `id` (zero FastAPI/Uvicorn dependency, auto GPU/CPU device selection,
/// and parent-PID watchdog so it exits cleanly if `k-pdf` closes).
pub fn server_script_for(id: VoiceModelId) -> String {
    let backend_code = match id {
        VoiceModelId::Chatterbox => {
            r#"
def load_engine():
    import torch
    device = "cuda" if torch.cuda.is_available() else ("mps" if getattr(torch.backends, "mps", None) and torch.backends.mps.is_available() else "cpu")
    print(f"[k-pdf chatterbox] loading on device={device}...", flush=True)
    try:
        from chatterbox.tts_turbo import ChatterboxTurboTTS
        model = ChatterboxTurboTTS.from_pretrained(device=device)
        print("[k-pdf chatterbox] loaded ChatterboxTurboTTS (350M)", flush=True)
        return ("chatterbox", model, int(model.sr))
    except Exception as e:
        print(f"[k-pdf chatterbox] Turbo unavailable ({e}), falling back to standard ChatterboxTTS...", flush=True)
        from chatterbox.tts import ChatterboxTTS
        model = ChatterboxTTS.from_pretrained(device=device)
        print("[k-pdf chatterbox] loaded ChatterboxTTS (500M)", flush=True)
        return ("chatterbox", model, int(model.sr))

def synth(engine, text, voice, speed):
    _, model, sr = engine
    wav = model.generate(text)
    if hasattr(wav, "detach"):
        wav = wav.detach().cpu().numpy()
    return sr, wav
"#
        }
        VoiceModelId::Orpheus3b => {
            r#"
def load_engine():
    from orpheus_cpp import OrpheusCpp
    print("[k-pdf orpheus] loading OrpheusCpp (GGUF + SNAC)...", flush=True)
    model = OrpheusCpp()
    print("[k-pdf orpheus] ready", flush=True)
    return ("orpheus", model, 24000)

def synth(engine, text, voice, speed):
    _, model, _ = engine
    v = voice or "tara"
    sr, samples = model.tts(text, options={"voice_id": v})
    return int(sr), samples
"#
        }
        VoiceModelId::F5Tts => {
            r#"
def load_engine():
    import importlib.resources, torch
    from f5_tts.api import F5TTS
    device = "cuda" if torch.cuda.is_available() else ("mps" if getattr(torch.backends, "mps", None) and torch.backends.mps.is_available() else "cpu")
    print(f"[k-pdf f5-tts] loading F5TTS on device={device}...", flush=True)
    model = F5TTS(device=device)
    ref_wav = str(importlib.resources.files("f5_tts").joinpath("infer/examples/basic/basic_ref_en.wav"))
    ref_text = "Some call me nature, others call me mother nature."
    nfe = 32 if device in ("cuda", "mps") else 16
    print(f"[k-pdf f5-tts] ready (nfe_step={nfe})", flush=True)
    return ("f5-tts", model, ref_wav, ref_text, nfe)

def synth(engine, text, voice, speed):
    _, model, ref_wav, ref_text, nfe = engine
    wav, sr, _ = model.infer(
        ref_file=ref_wav,
        ref_text=ref_text,
        gen_text=text,
        nfe_step=nfe,
        speed=float(speed),
    )
    return int(sr), wav
"#
        }
        VoiceModelId::SesameCsm => {
            r#"
def load_engine():
    import torch
    from transformers import AutoProcessor, CsmForConditionalGeneration
    device = "cuda" if torch.cuda.is_available() else ("mps" if getattr(torch.backends, "mps", None) and torch.backends.mps.is_available() else "cpu")
    dtype = torch.float16 if device in ("cuda", "mps") else torch.float32
    print(f"[k-pdf csm-1b] loading sesame/csm-1b on device={device}...", flush=True)
    processor = AutoProcessor.from_pretrained("sesame/csm-1b")
    model = CsmForConditionalGeneration.from_pretrained("sesame/csm-1b", torch_dtype=dtype).to(device)
    print("[k-pdf csm-1b] ready", flush=True)
    return ("csm-1b", processor, model, device)

def synth(engine, text, voice, speed):
    import torch
    _, processor, model, device = engine
    spk = voice if voice in ("0", "1") else "0"
    inputs = processor(f"[{spk}]{text}", add_special_tokens=True).to(device)
    with torch.no_grad():
        audio = model.generate(**inputs, output_audio=True)
    if isinstance(audio, (list, tuple)):
        audio = audio[0]
    if hasattr(audio, "detach"):
        audio = audio.detach().cpu().numpy()
    return 24000, audio
"#
        }
        _ => "",
    };

    format!(
        r#"#!/usr/bin/env python3
import argparse, io, json, os, sys, threading, time, wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import numpy as np

{backend_code}

ENGINE = None
ENGINE_LOCK = threading.Lock()

def to_wav_bytes(sr, samples):
    arr = np.asarray(samples).squeeze()
    if arr.ndim > 1:
        arr = arr.mean(axis=0 if arr.shape[0] < arr.shape[-1] else -1)
    if np.issubdtype(arr.dtype, np.floating):
        arr = np.clip(arr, -1.0, 1.0)
        pcm = (arr * 32767.0).astype(np.int16)
    else:
        pcm = arr.astype(np.int16)
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(int(sr))
        wf.writeframes(pcm.tobytes())
    return buf.getvalue()

class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def do_GET(self):
        if self.path in ("/health", "/v1/models", "/"):
            body = json.dumps({{"status": "ok", "model": "{model_id}"}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        if not self.path.endswith("/audio/speech"):
            self.send_response(404)
            self.end_headers()
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            req = json.loads(self.rfile.read(length).decode("utf-8"))
            text = (req.get("input") or "").strip()
            voice = req.get("voice") or ""
            speed = float(req.get("speed") or 1.0)
            if not text:
                wav = to_wav_bytes(24000, np.zeros(240, dtype=np.int16))
            else:
                with ENGINE_LOCK:
                    sr, samples = synth(ENGINE, text, voice, speed)
                wav = to_wav_bytes(sr, samples)
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Content-Length", str(len(wav)))
            self.end_headers()
            self.wfile.write(wav)
        except Exception as e:
            msg = str(e).encode("utf-8")
            self.send_response(500)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(msg)))
            self.end_headers()
            self.wfile.write(msg)

def watch_parent(ppid):
    if ppid <= 1:
        return
    while True:
        time.sleep(2.0)
        try:
            os.kill(ppid, 0)
        except OSError:
            os._exit(0)

def main():
    global ENGINE
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8004)
    ap.add_argument("--parent-pid", type=int, default=0)
    args = ap.parse_args()
    if args.parent_pid > 1 and os.name != "nt":
        threading.Thread(target=watch_parent, args=(args.parent_pid,), daemon=True).start()
    ENGINE = load_engine()
    srv = ThreadingHTTPServer((args.host, args.port), Handler)
    print(f"[k-pdf {model_id}] listening on http://{{args.host}}:{{args.port}}", flush=True)
    srv.serve_forever()

if __name__ == "__main__":
    main()
"#,
        model_id = id.id(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_server_scripts_for_all_managed_models() {
        for id in [
            VoiceModelId::Chatterbox,
            VoiceModelId::Orpheus3b,
            VoiceModelId::F5Tts,
            VoiceModelId::SesameCsm,
        ] {
            let script = server_script_for(id);
            assert!(script.contains("/audio/speech"));
            assert!(script.contains("def load_engine():"));
            assert!(script.contains("def synth("));
            assert!(script.contains("ThreadingHTTPServer"));
        }
    }

    #[test]
    fn parses_endpoint_ports_and_localhost() {
        assert_eq!(endpoint_port(VoiceModelId::Chatterbox, "http://127.0.0.1:8004"), 8004);
        assert_eq!(endpoint_port(VoiceModelId::Orpheus3b, "http://localhost:5055/v1"), 5055);
        assert!(is_localhost_endpoint("http://127.0.0.1:8004"));
        assert!(is_localhost_endpoint("http://localhost:5005"));
        assert!(!is_localhost_endpoint("http://192.168.1.42:8004"));
    }
}
