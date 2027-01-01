//! Cross-platform `espeak-ng` discovery, silent invocation, and one-click
//! portable Windows installer (SHA-256 verified official `espeak-ng.msi`).
//!
//! On Windows, the official `espeak-ng` installer places `espeak-ng.exe` under
//! `C:\Program Files\eSpeak NG\` without always adding it to `PATH`, and GUI
//! `.app` bundles on macOS do not inherit Homebrew's `PATH`. This module finds
//! `espeak-ng` across managed folders, `PATH`, and standard OS install paths,
//! invokes it without flashing a console window on Windows, and offers a
//! zero-admin portable Windows installer (`msiexec /a`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::catalog::voice_dirs_with;
#[cfg(windows)]
use super::catalog::verify_file_sha256;

/// Official eSpeak NG 1.52.0 Windows MSI release.
pub const ESPEAK_WIN_MSI_URL: &str =
    "https://github.com/espeak-ng/espeak-ng/releases/download/1.52.0/espeak-ng.msi";
pub const ESPEAK_WIN_MSI_BYTES: u64 = 12_765_862;
pub const ESPEAK_WIN_MSI_SHA256: &str =
    "7f673c709ea5dd579d3b5ebb98688cc575328a6ab7438d2bc405b88cedaeafb9";

/// Folder inside `voices_dir` where k-pdf's portable `espeak-ng` install lives.
pub fn espeak_tools_dir(voices_dir: &Path) -> PathBuf {
    voices_dir.join("tools").join("espeak-ng")
}

/// Locates `espeak-ng` across:
/// 1. k-pdf's managed `voices/tools/espeak-ng/` folder,
/// 2. the user's `PATH`,
/// 3. standard OS install folders (Windows `Program Files\eSpeak NG`, macOS Homebrew).
pub fn find_espeak_ng(custom_dir: Option<&Path>) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "espeak-ng.exe" } else { "espeak-ng" };

    // 1. Portable install managed by k-pdf inside voices directories.
    for dir in voice_dirs_with(custom_dir) {
        let root = espeak_tools_dir(&dir);
        if let Some(found) = find_file_recursive(&root, bin_name, 4) {
            return Some(found);
        }
    }

    // 2. PATH lookup.
    if let Some(found) = find_on_path(bin_name) {
        return Some(found);
    }

    // 3. Standard OS install locations not always present on GUI PATH.
    #[cfg(windows)]
    {
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(env_key) {
                let p = PathBuf::from(base).join("eSpeak NG").join("espeak-ng.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let p = PathBuf::from(local).join("Programs").join("eSpeak NG").join("espeak-ng.exe");
            if p.is_file() {
                return Some(p);
            }
        }
        for fallback in [
            r"C:\Program Files\eSpeak NG\espeak-ng.exe",
            r"C:\Program Files (x86)\eSpeak NG\espeak-ng.exe",
        ] {
            let p = PathBuf::from(fallback);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for p in ["/opt/homebrew/bin/espeak-ng", "/usr/local/bin/espeak-ng"] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }

    None
}

/// Runs `espeak-ng --ipa -q -v <voice> -- <clause>` using [`find_espeak_ng`],
/// passing `--path=<data_parent>` when a portable `espeak-ng-data` directory
/// sits alongside the executable, and suppressing console windows on Windows.
pub fn run_espeak_ipa(clause: &str, voice: &str, custom_dir: Option<&Path>) -> Option<String> {
    let bin = find_espeak_ng(custom_dir)?;
    let mut cmd = Command::new(&bin);
    if let Some(data_parent) = find_espeak_data_parent(&bin) {
        cmd.arg(format!("--path={}", data_parent.display()));
    }
    cmd.args(["--ipa", "-q", "-v", voice, "--", clause])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    hide_console_window(&mut cmd);

    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Downloads the official SHA-256-verified `espeak-ng.msi` on Windows and
/// extracts it portably (no admin/UAC required) into `target_dir/tools/espeak-ng/`.
pub fn install_espeak_ng_windows(target_dir: &Path) -> Result<PathBuf, String> {
    #[cfg(not(windows))]
    {
        let _ = target_dir;
        Err("One-click espeak-ng install is for Windows. On Linux run `sudo apt install espeak-ng` or `sudo dnf install espeak-ng`; on macOS run `brew install espeak-ng`.".into())
    }
    #[cfg(windows)]
    {
        let dest_root = espeak_tools_dir(target_dir);
        std::fs::create_dir_all(&dest_root)
            .map_err(|e| format!("Could not create {}: {e}", dest_root.display()))?;
        let msi_path = dest_root.join("espeak-ng.msi.part");
        let _ = std::fs::remove_file(&msi_path);

        // Download using Windows' built-in curl.exe, falling back to PowerShell.
        let mut dl = Command::new("curl.exe");
        dl.args(["-fL", "--silent", "--show-error", "-o", &msi_path.to_string_lossy(), ESPEAK_WIN_MSI_URL])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console_window(&mut dl);
        let ok = dl.status().is_ok_and(|s| s.success());
        if !ok {
            let mut ps = Command::new("powershell");
            ps.args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Invoke-WebRequest -UseBasicParsing -Uri '{}' -OutFile '{}'",
                    ESPEAK_WIN_MSI_URL,
                    msi_path.display().to_string().replace('\'', "''")
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            hide_console_window(&mut ps);
            let status = ps
                .status()
                .map_err(|e| format!("Could not download espeak-ng.msi: {e}"))?;
            if !status.success() {
                let _ = std::fs::remove_file(&msi_path);
                return Err(format!("Failed to download espeak-ng.msi (exit {status})."));
            }
        }

        if let Err(e) = verify_file_sha256(&msi_path, ESPEAK_WIN_MSI_SHA256) {
            let _ = std::fs::remove_file(&msi_path);
            return Err(e);
        }

        let abs_msi = std::path::absolute(&msi_path).unwrap_or_else(|_| msi_path.clone());
        let abs_dest = std::path::absolute(&dest_root).unwrap_or_else(|_| dest_root.clone());
        let dest_str = abs_dest.to_string_lossy();
        let target_arg = format!("TARGETDIR={}", dest_str.trim_end_matches(['\\', '/']));

        // `msiexec /a` performs a portable administrative extract (no UAC / admin rights needed).
        let mut ex = Command::new("msiexec");
        ex.args(["/a", &abs_msi.to_string_lossy(), "/qn", &target_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console_window(&mut ex);
        let status = ex
            .status()
            .map_err(|e| format!("Could not run msiexec to extract espeak-ng: {e}"))?;
        let _ = std::fs::remove_file(&msi_path);
        if !status.success() {
            return Err(format!(
                "Could not extract espeak-ng.msi (exit {status}). You can also run `winget install eSpeak-NG.eSpeak-NG`."
            ));
        }

        find_espeak_ng(Some(target_dir)).ok_or_else(|| {
            format!(
                "Extracted espeak-ng.msi, but could not locate espeak-ng.exe inside {}.",
                dest_root.display()
            )
        })
    }
}

fn find_espeak_data_parent(bin: &Path) -> Option<PathBuf> {
    let parent = bin.parent()?;
    if parent.join("espeak-ng-data").is_dir() {
        return Some(parent.to_path_buf());
    }
    if let Some(grand) = parent.parent()
        && grand.join("espeak-ng-data").is_dir()
    {
        return Some(grand.to_path_buf());
    }
    None
}

fn find_file_recursive(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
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
            && let Some(found) = find_file_recursive(&p, name, depth - 1)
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

/// Creates a [`Command`] configured not to flash a console window on Windows
/// (`CREATE_NO_WINDOW`). On non-Windows platforms this is identical to
/// [`Command::new`].
pub fn silent_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    hide_console_window(&mut cmd);
    cmd
}

/// Applies `CREATE_NO_WINDOW` to `cmd` on Windows so GUI builds never flash a
/// transient terminal window when running helper CLI tools.
pub fn hide_console_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_msi_digest_is_valid_sha256() {
        assert_eq!(ESPEAK_WIN_MSI_SHA256.len(), 64);
        assert!(ESPEAK_WIN_MSI_SHA256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    }
}
