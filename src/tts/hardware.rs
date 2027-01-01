//! Cross-platform hardware capability scanner for Read Aloud voice models.
//!
//! Probes CPU cores/SIMD, system RAM, GPU & VRAM (NVIDIA, AMD ROCm/DRM,
//! Apple Silicon unified memory), free disk space, and optional helper tools
//! (`espeak-ng`, `python3`, `docker`) using only the Rust standard library and
//! lightweight OS queries, then rates each voice model's compatibility on this
//! machine.

use std::path::Path;
use std::process::Stdio;

use super::catalog::{VoiceBackend, VoiceModelSpec};
use super::espeak::silent_command;

/// Detected GPU accelerator (dedicated VRAM or Apple Silicon unified memory).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    pub vram_mb: u64,
    /// True on Apple Silicon where GPU shares system RAM via Metal.
    pub unified_memory: bool,
}

/// Snapshot of the user's machine hardware relevant to local neural TTS.
#[derive(Clone, Debug)]
pub struct HardwareReport {
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub arch: &'static str,
    pub simd: &'static str,
    pub total_ram_mb: u64,
    pub avail_ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub free_disk_mb: Option<u64>,
    pub has_espeak: bool,
    pub has_python: bool,
    pub has_docker: bool,
}

impl HardwareReport {
    /// Scans the current machine's CPU, RAM, GPU/VRAM, free disk space at `disk_probe_dir`,
    /// and optional helper tools.
    pub fn scan(disk_probe_dir: Option<&Path>) -> Self {
        let cpu_cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let arch = std::env::consts::ARCH;
        let simd = detect_simd();
        let cpu_name = detect_cpu_name();
        let (total_ram_mb, avail_ram_mb) = detect_ram_mb();
        let gpus = detect_gpus(total_ram_mb);
        let free_disk_mb = disk_probe_dir.and_then(detect_free_disk_mb);
        let has_espeak = super::espeak::find_espeak_ng(disk_probe_dir).is_some() || command_exists("espeak");
        let has_python = command_exists("python3") || command_exists("python");
        let has_docker = command_exists("docker");

        HardwareReport {
            cpu_name,
            cpu_cores,
            arch,
            simd,
            total_ram_mb,
            avail_ram_mb,
            gpus,
            free_disk_mb,
            has_espeak,
            has_python,
            has_docker,
        }
    }

    /// Best GPU VRAM in MiB (or 0 if no compatible GPU was detected).
    pub fn best_vram_mb(&self) -> u64 {
        self.gpus.iter().map(|g| g.vram_mb).max().unwrap_or(0)
    }

    /// Concise single-line GPU summary for UI and CLI display.
    pub fn gpu_summary(&self) -> String {
        if self.gpus.is_empty() {
            return "No CUDA/ROCm/Metal GPU detected (CPU only)".into();
        }
        self.gpus
            .iter()
            .map(|g| {
                let gb = g.vram_mb as f64 / 1024.0;
                if g.unified_memory {
                    format!("{} (~{gb:.1} GB unified VRAM)", g.name)
                } else {
                    format!("{} ({gb:.1} GB VRAM)", g.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Concise RAM summary for UI and CLI display.
    pub fn ram_summary(&self) -> String {
        if self.total_ram_mb == 0 {
            return "Unknown".into();
        }
        let tot = self.total_ram_mb as f64 / 1024.0;
        if self.avail_ram_mb > 0 {
            let av = self.avail_ram_mb as f64 / 1024.0;
            format!("{tot:.1} GB total ({av:.1} GB available)")
        } else {
            format!("{tot:.1} GB total")
        }
    }

    /// Evaluates whether `spec` can run comfortably on this machine.
    pub fn evaluate(&self, spec: &VoiceModelSpec) -> Compatibility {
        let req = &spec.hardware;
        let total_ram_gb = self.total_ram_mb as f64 / 1024.0;
        let vram_gb = self.best_vram_mb() as f64 / 1024.0;
        let mut notes: Vec<String> = Vec::new();
        let mut status = CompatibilityStatus::Recommended;

        // 1. Disk space check (when known).
        if let Some(free_mb) = self.free_disk_mb
            && req.disk_mb > 0
            && free_mb < req.disk_mb + 256
        {
            status = CompatibilityStatus::Insufficient;
            notes.push(format!(
                "Needs ~{:.1} GB free disk space, but only {:.1} GB is free in the voices folder.",
                req.disk_mb as f64 / 1024.0,
                free_mb as f64 / 1024.0,
            ));
        }

        // 2. System RAM check.
        if self.total_ram_mb > 0 {
            if total_ram_gb + 0.25 < req.min_ram_gb as f64 {
                status = CompatibilityStatus::Insufficient;
                notes.push(format!(
                    "Needs at least {} GB RAM (detected {:.1} GB).",
                    req.min_ram_gb, total_ram_gb
                ));
            } else if total_ram_gb + 0.25 < req.rec_ram_gb as f64
                && status == CompatibilityStatus::Recommended
            {
                status = CompatibilityStatus::CanRunSlowly;
                notes.push(format!(
                    "Meets minimum {} GB RAM, though {} GB+ is recommended (detected {:.1} GB).",
                    req.min_ram_gb, req.rec_ram_gb, total_ram_gb
                ));
            }
        }

        // 3. GPU / VRAM check for heavy LLM & diffusion TTS models (with CPU-mode fallback).
        if req.min_vram_gb > 0 {
            if self.gpus.is_empty() {
                let cpu_ok = req.min_cpu_cores > 0
                    && self.cpu_cores >= req.min_cpu_cores
                    && (self.total_ram_mb == 0 || total_ram_gb + 0.25 >= req.min_cpu_ram_gb as f64);
                if cpu_ok {
                    if status == CompatibilityStatus::Recommended {
                        status = CompatibilityStatus::CanRunSlowly;
                    }
                    notes.push(format!(
                        "No GPU detected — will run automatically in CPU mode on your {}-core CPU ({}). A GPU with {} GB+ VRAM makes synthesis near-instant.",
                        self.cpu_cores, req.cpu_speed_note, req.min_vram_gb
                    ));
                } else {
                    status = CompatibilityStatus::Insufficient;
                    notes.push(format!(
                        "Needs a CUDA/ROCm/Apple Silicon GPU with >= {} GB VRAM, or a strong CPU (>= {} threads & >= {} GB RAM) for slow CPU mode.",
                        req.min_vram_gb, req.min_cpu_cores.max(8), req.min_cpu_ram_gb.max(16)
                    ));
                }
            } else if vram_gb + 0.25 < req.min_vram_gb as f64 {
                let cpu_ok = req.min_cpu_cores > 0
                    && self.cpu_cores >= req.min_cpu_cores
                    && (self.total_ram_mb == 0 || total_ram_gb + 0.25 >= req.min_cpu_ram_gb as f64);
                if cpu_ok {
                    if status == CompatibilityStatus::Recommended {
                        status = CompatibilityStatus::CanRunSlowly;
                    }
                    notes.push(format!(
                        "GPU VRAM ({:.1} GB on {}) is below {} GB; will fall back to CPU mode ({}).",
                        vram_gb, self.gpus[0].name, req.min_vram_gb, req.cpu_speed_note
                    ));
                } else {
                    status = CompatibilityStatus::Insufficient;
                    notes.push(format!(
                        "Needs at least {} GB GPU VRAM (detected {:.1} GB on {}).",
                        req.min_vram_gb, vram_gb, self.gpus[0].name
                    ));
                }
            } else if vram_gb + 0.25 < req.rec_vram_gb as f64
                && status == CompatibilityStatus::Recommended
            {
                status = CompatibilityStatus::CanRunSlowly;
                notes.push(format!(
                    "Detected {:.1} GB VRAM — meets minimum ({} GB), though {} GB+ VRAM is recommended for fastest synthesis.",
                    vram_gb, req.min_vram_gb, req.rec_vram_gb
                ));
            }
        } else if self.cpu_cores < 4 && req.rec_ram_gb >= 4 && status == CompatibilityStatus::Recommended {
            status = CompatibilityStatus::CanRunSlowly;
            notes.push(format!(
                "Detected {} CPU threads — runs offline, though a 4+ core CPU is recommended for fastest synthesis.",
                self.cpu_cores
            ));
        }

        // 4. Optional helper hints.
        if spec.benefits_from_espeak && !self.has_espeak {
            let hint = if cfg!(windows) {
                "Tip: `espeak-ng` is not installed; built-in fallback pronunciation will be used. Click \"Install espeak-ng\" below (12 MB, no admin needed) or run `winget install eSpeak-NG.eSpeak-NG` — or use Supertonic 2, which does not need espeak-ng."
            } else {
                "Tip: `espeak-ng` is not installed; built-in fallback pronunciation will be used. Installing `espeak-ng` noticeably improves pronunciation accuracy (or use Supertonic 2, which does not need it)."
            };
            notes.push(hint.into());
        }
        if matches!(spec.backend, VoiceBackend::LocalServer { .. }) && !self.has_python {
            if status == CompatibilityStatus::Recommended {
                status = CompatibilityStatus::CanRunSlowly;
            }
            notes.push(
                "Python 3 (3.10–3.12) was not found on PATH. Install Python 3 for one-click auto-setup, or connect to an external OpenAI-compatible TTS server URL.".into(),
            );
        }

        let headline = match status {
            CompatibilityStatus::Recommended => match spec.backend {
                VoiceBackend::NativeCpu => format!(
                    "Compatible — runs smoothly offline on your {}-core {} CPU",
                    self.cpu_cores, self.arch
                ),
                VoiceBackend::LocalServer { .. } => format!(
                    "GPU ready ({}) — one-click auto-setup supported",
                    self.gpu_summary()
                ),
            },
            CompatibilityStatus::CanRunSlowly => {
                if req.min_vram_gb > 0 && self.gpus.is_empty() {
                    "CPU mode (slower than GPU) — auto-setup supported".into()
                } else {
                    "Tight hardware — can run, may be slower than recommended".into()
                }
            }
            CompatibilityStatus::Insufficient => "Not recommended on this machine — below minimum hardware requirements".into(),
        };

        Compatibility { status, headline, notes }
    }
}

/// Overall verdict from comparing a model's requirements against detected hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatibilityStatus {
    Recommended,
    CanRunSlowly,
    Insufficient,
}

impl CompatibilityStatus {
    pub fn badge(self) -> &'static str {
        match self {
            CompatibilityStatus::Recommended => "Compatible",
            CompatibilityStatus::CanRunSlowly => "CPU / Slow",
            CompatibilityStatus::Insufficient => "Insufficient HW",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Compatibility {
    pub status: CompatibilityStatus,
    pub headline: String,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Platform probes (zero external crates)
// ---------------------------------------------------------------------------

fn detect_simd() -> &'static str {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx512f") {
            "AVX-512"
        } else if std::arch::is_x86_feature_detected!("avx2") {
            "AVX2"
        } else if std::arch::is_x86_feature_detected!("sse4.2") {
            "SSE4.2"
        } else {
            "Scalar"
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        "NEON"
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        "Standard"
    }
}

fn detect_cpu_name() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in info.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && matches!(k.trim(), "model name" | "Hardware" | "Model")
                {
                    let cleaned = v.trim();
                    if !cleaned.is_empty() {
                        return cleaned.to_string();
                    }
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(s) = run_stdout("sysctl", &["-n", "machdep.cpu.brand_string"])
            && !s.is_empty()
        {
            return s;
        }
    }
    #[cfg(windows)]
    {
        if let Ok(id) = std::env::var("PROCESSOR_IDENTIFIER")
            && !id.trim().is_empty()
        {
            return id;
        }
    }
    format!("{} CPU", std::env::consts::ARCH)
}

fn detect_ram_mb() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
            let mut total_kb = 0u64;
            let mut avail_kb = 0u64;
            for line in info.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    total_kb = parse_first_u64(rest);
                } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    avail_kb = parse_first_u64(rest);
                }
            }
            return (total_kb / 1024, avail_kb / 1024);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(s) = run_stdout("sysctl", &["-n", "hw.memsize"])
            && let Ok(bytes) = s.trim().parse::<u64>()
        {
            let mb = bytes / (1024 * 1024);
            return (mb, 0);
        }
    }
    #[cfg(windows)]
    {
        if let Some(s) = run_stdout(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_OperatingSystem | ForEach-Object { \"$($_.TotalVisibleMemorySize) $($_.FreePhysicalMemory)\" })",
            ],
        ) {
            let mut parts = s.split_whitespace();
            let tot = parts.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1024;
            let free = parts.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1024;
            if tot > 0 {
                return (tot, free);
            }
        }
    }
    (0, 0)
}

fn detect_gpus(total_ram_mb: u64) -> Vec<GpuInfo> {
    let mut gpus = Vec::new();

    // 1. NVIDIA GPUs via `nvidia-smi` (Linux & Windows).
    if let Some(out) = run_stdout(
        "nvidia-smi",
        &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"],
    ) {
        for line in out.lines() {
            if let Some((name, mem)) = line.rsplit_once(',') {
                let name = name.trim();
                let vram_mb = mem.trim().parse::<u64>().unwrap_or(0);
                if !name.is_empty() && vram_mb > 0 {
                    gpus.push(GpuInfo {
                        name: name.to_string(),
                        vram_mb,
                        unified_memory: false,
                    });
                }
            }
        }
    }

    // 2. AMD discrete GPUs on Linux via sysfs VRAM counters (only if not already captured).
    #[cfg(target_os = "linux")]
    if gpus.is_empty()
        && let Ok(entries) = std::fs::read_dir("/sys/class/drm")
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("card") || name_str.contains('-') {
                continue;
            }
            let dev = entry.path().join("device");
            let vram_path = dev.join("mem_info_vram_total");
            if let Ok(raw) = std::fs::read_to_string(&vram_path)
                && let Ok(bytes) = raw.trim().parse::<u64>()
                && bytes >= 512 * 1024 * 1024
            {
                let vendor = std::fs::read_to_string(dev.join("vendor")).unwrap_or_default();
                let label = if vendor.trim().eq_ignore_ascii_case("0x1002") {
                    "AMD Radeon GPU (ROCm/DRM)"
                } else {
                    "Discrete GPU"
                };
                gpus.push(GpuInfo {
                    name: label.to_string(),
                    vram_mb: bytes / (1024 * 1024),
                    unified_memory: false,
                });
            }
        }
    }

    // 3. Apple Silicon unified memory GPU (macOS arm64).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if gpus.is_empty() && total_ram_mb > 0 {
        let chip = run_stdout("sysctl", &["-n", "machdep.cpu.brand_string"])
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Apple Silicon GPU".into());
        // macOS allows Metal workloads to wire roughly 75% of unified memory.
        gpus.push(GpuInfo {
            name: format!("{chip} (Metal)"),
            vram_mb: (total_ram_mb * 3) / 4,
            unified_memory: true,
        });
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let _ = total_ram_mb;

    gpus
}

fn detect_free_disk_mb(dir: &Path) -> Option<u64> {
    // Walk up to the nearest existing ancestor so we can query disk space even
    // before the voices folder has been created.
    let mut probe = dir;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    #[cfg(not(windows))]
    {
        let out = run_stdout("df", &["-Pk", &probe.to_string_lossy()])?;
        let line = out.lines().nth(1)?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        // POSIX `df -Pk`: Filesystem 1024-blocks Used Available Capacity Mounted
        let avail_kb = cols.get(3)?.parse::<u64>().ok()?;
        Some(avail_kb / 1024)
    }
    #[cfg(windows)]
    {
        let _ = probe;
        None
    }
}

fn command_exists(bin: &str) -> bool {
    let checker = if cfg!(windows) { "where" } else { "which" };
    silent_command(checker)
        .arg(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_stdout(bin: &str, args: &[&str]) -> Option<String> {
    let out = silent_command(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(target_os = "linux")]
fn parse_first_u64(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u64>().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts::catalog::VoiceModelId;

    #[test]
    fn compatibility_rates_cpu_fallback_and_gpu_models_accurately() {
        let low_end_cpu = HardwareReport {
            cpu_name: "Low Power CPU".into(),
            cpu_cores: 4,
            arch: "x86_64",
            simd: "AVX2",
            total_ram_mb: 8 * 1024,
            avail_ram_mb: 4 * 1024,
            gpus: Vec::new(),
            free_disk_mb: Some(50 * 1024),
            has_espeak: true,
            has_python: true,
            has_docker: false,
        };
        assert_eq!(
            low_end_cpu.evaluate(VoiceModelId::Kokoro82m.spec()).status,
            CompatibilityStatus::Recommended
        );
        assert_eq!(
            low_end_cpu.evaluate(VoiceModelId::Orpheus3b.spec()).status,
            CompatibilityStatus::Insufficient
        );

        let beefy_cpu = HardwareReport {
            cpu_cores: 16,
            total_ram_mb: 32 * 1024,
            avail_ram_mb: 20 * 1024,
            ..low_end_cpu.clone()
        };
        assert_eq!(
            beefy_cpu.evaluate(VoiceModelId::Chatterbox.spec()).status,
            CompatibilityStatus::CanRunSlowly
        );
        assert_eq!(
            beefy_cpu.evaluate(VoiceModelId::Orpheus3b.spec()).status,
            CompatibilityStatus::CanRunSlowly
        );
        assert_eq!(
            beefy_cpu.evaluate(VoiceModelId::F5Tts.spec()).status,
            CompatibilityStatus::CanRunSlowly
        );
        assert_eq!(
            beefy_cpu.evaluate(VoiceModelId::SesameCsm.spec()).status,
            CompatibilityStatus::CanRunSlowly
        );

        let with_rtx = HardwareReport {
            gpus: vec![GpuInfo {
                name: "NVIDIA RTX 4080".into(),
                vram_mb: 16 * 1024,
                unified_memory: false,
            }],
            ..beefy_cpu
        };
        assert_eq!(
            with_rtx.evaluate(VoiceModelId::Orpheus3b.spec()).status,
            CompatibilityStatus::Recommended
        );
        assert_eq!(
            with_rtx.evaluate(VoiceModelId::Chatterbox.spec()).status,
            CompatibilityStatus::Recommended
        );
        assert_eq!(
            with_rtx.evaluate(VoiceModelId::F5Tts.spec()).status,
            CompatibilityStatus::Recommended
        );
        assert_eq!(
            with_rtx.evaluate(VoiceModelId::SesameCsm.spec()).status,
            CompatibilityStatus::Recommended
        );
    }
}
