//! Self-updater: checks GitHub Releases for newer versions of k-pdf, downloads
//! the platform archive with SHA-256 verification, replaces the existing
//! installation cleanly in place (Linux, Windows, and macOS), and relaunches.

use std::cmp::Ordering;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// GitHub Releases API endpoint for the latest stable release.
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/KabilanMA/k-pdf/releases/latest";
/// Minimum interval between automatic background update checks (12 hours).
const AUTO_CHECK_INTERVAL_SECS: u64 = 12 * 3600;

/// Semantic version parsed from a release tag or `CARGO_PKG_VERSION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    /// Current compiled version of k-pdf.
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version { major: 0, minor: 0, patch: 0, pre: None })
    }

    /// Parses `"v0.1.7"`, `"0.1.7"`, or `"0.2.0-rc.1"`.
    pub fn parse(raw: &str) -> Option<Version> {
        let s = raw.trim().strip_prefix(['v', 'V']).unwrap_or(raw.trim());
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Version { major, minor, patch, pre })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// One downloadable release file attached to a GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// Metadata about an available k-pdf release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub published_at: String,
    pub asset: ReleaseAsset,
    pub checksum_url: Option<String>,
}

/// Outcome of checking for updates.
#[derive(Clone, Debug)]
pub enum CheckResult {
    UpToDate { current: Version, latest: Version },
    Available(ReleaseInfo),
}

/// Live progress reported while downloading and applying an update.
#[derive(Clone, Debug)]
pub enum UpdateStage {
    Downloading { downloaded: u64, total: u64 },
    Verifying,
    Extracting,
    Installing,
    /// Update applied (or handoff script launched). When `handoff_started` is
    /// `true`, the caller should simply exit so the OS handoff script swaps
    /// the binaries and relaunches; when `false`, the caller should spawn
    /// `relaunch_exe` and then exit.
    ReadyToRestart { relaunch_exe: PathBuf, handoff_started: bool },
}

/// Where the current k-pdf binary lives on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallTarget {
    /// Linux prefix installation (e.g. `~/.local/bin/k-pdf` or `/usr/local/bin/k-pdf`).
    LinuxPrefix { prefix: PathBuf, bin_dir: PathBuf, exe: PathBuf },
    /// Unpacked portable directory (Windows zip folder or Linux extracted folder).
    PortableDir { dir: PathBuf, exe: PathBuf },
    /// macOS `.app` bundle (`.../k-pdf.app`).
    MacAppBundle { app_bundle: PathBuf, exe: PathBuf },
    /// Development build running from Cargo's `target/debug` or `target/release`.
    SourceBuild { exe: PathBuf },
}

impl InstallTarget {
    /// Detects the active installation layout from `current_exe()`.
    pub fn detect() -> Result<InstallTarget, String> {
        let raw_exe = std::env::current_exe().map_err(|e| format!("Could not locate the running k-pdf executable: {e}"))?;
        Self::classify(&raw_exe)
    }

    pub fn classify(raw_exe: &Path) -> Result<InstallTarget, String> {
        let canonical = std::fs::canonicalize(raw_exe).unwrap_or_else(|_| raw_exe.to_path_buf());
        if is_cargo_target_dir(&canonical) && std::env::var_os("K_PDF_ALLOW_SOURCE_UPDATE").is_none() {
            return Ok(InstallTarget::SourceBuild { exe: canonical });
        }

        if cfg!(target_os = "macos")
            && let Some(bundle) = find_macos_app_bundle(&canonical)
        {
            return Ok(InstallTarget::MacAppBundle { app_bundle: bundle, exe: canonical });
        }

        let dir = raw_exe
            .parent()
            .ok_or_else(|| format!("Could not determine installation folder for {}", raw_exe.display()))?
            .to_path_buf();

        if cfg!(target_os = "linux")
            && dir.file_name().and_then(|n| n.to_str()) == Some("bin")
            && let Some(prefix) = dir.parent()
        {
            let looks_like_prefix = prefix.join("share").is_dir()
                || prefix.ends_with(".local")
                || prefix == Path::new("/usr/local")
                || prefix == Path::new("/usr");
            if looks_like_prefix {
                return Ok(InstallTarget::LinuxPrefix {
                    prefix: prefix.to_path_buf(),
                    bin_dir: dir,
                    exe: raw_exe.to_path_buf(),
                });
            }
        }

        Ok(InstallTarget::PortableDir { dir, exe: raw_exe.to_path_buf() })
    }

    /// Human-readable location shown in the Update dialog.
    pub fn display_location(&self) -> String {
        match self {
            InstallTarget::LinuxPrefix { prefix, .. } => prefix.display().to_string(),
            InstallTarget::PortableDir { dir, .. } => dir.display().to_string(),
            InstallTarget::MacAppBundle { app_bundle, .. } => app_bundle.display().to_string(),
            InstallTarget::SourceBuild { exe } => exe.display().to_string(),
        }
    }
}

fn is_cargo_target_dir(path: &Path) -> bool {
    let mut parts = path.components().rev();
    let _file = parts.next();
    let profile = parts.next().and_then(|c| c.as_os_str().to_str());
    let parent = parts.next().and_then(|c| c.as_os_str().to_str());
    matches!(profile, Some("debug" | "release")) && parent == Some("target")
}

fn find_macos_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app = contents.parent()?;
    if app.extension().and_then(|e| e.to_str()) == Some("app") {
        Some(app.to_path_buf())
    } else {
        None
    }
}

/// Persisted user update preferences and last check timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateSettings {
    pub auto_check: bool,
    pub last_check: u64,
    pub skipped_version: Option<String>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        UpdateSettings { auto_check: true, last_check: 0, skipped_version: None }
    }
}

fn state_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home.map(|h| h.join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| home.map(|h| h.join(".local/state")))
    }?;
    Some(base.join("k-pdf"))
}

fn settings_file() -> Option<PathBuf> {
    Some(state_dir()?.join("update"))
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl UpdateSettings {
    pub fn load() -> UpdateSettings {
        let raw = settings_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Self::parse(&raw)
    }

    pub fn parse(raw: &str) -> UpdateSettings {
        let mut s = UpdateSettings::default();
        for line in raw.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "auto_check" => s.auto_check = v != "false" && v != "0",
                "last_check" => {
                    if let Ok(ts) = v.parse() {
                        s.last_check = ts;
                    }
                }
                "skipped" if !v.is_empty() => s.skipped_version = Some(v.to_string()),
                _ => {}
            }
        }
        s
    }

    pub fn serialize(&self) -> String {
        let mut out = format!("auto_check={}\nlast_check={}\n", self.auto_check, self.last_check);
        if let Some(skip) = &self.skipped_version
            && !skip.contains(['\n', '\r'])
        {
            out.push_str(&format!("skipped={skip}\n"));
        }
        out
    }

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

    /// True if enough time has elapsed for a silent startup check.
    pub fn should_auto_check(&self) -> bool {
        self.auto_check && now_unix().saturating_sub(self.last_check) >= AUTO_CHECK_INTERVAL_SECS
    }

    pub fn is_skipped(&self, version: &Version) -> bool {
        self.skipped_version.as_deref().is_some_and(|s| s == version.to_string())
    }
}

/// Expected GitHub release archive suffix for the current OS and architecture.
pub fn platform_asset_suffix() -> String {
    if cfg!(windows) {
        "-windows-x86_64.zip".into()
    } else if cfg!(target_os = "macos") {
        "-macos-universal.dmg".into()
    } else {
        format!("-linux-{}.tar.gz", std::env::consts::ARCH)
    }
}

/// Queries GitHub Releases for the latest stable version and compares it to
/// [`Version::current`].
pub fn check_for_updates() -> Result<CheckResult, String> {
    let url = std::env::var("K_PDF_UPDATE_URL").unwrap_or_else(|_| LATEST_RELEASE_URL.to_string());
    let body = fetch_text(&url)?;
    let suffix = platform_asset_suffix();
    let release = parse_github_release_json(&body, &suffix)?;
    let current = Version::current();
    if release.version > current {
        Ok(CheckResult::Available(release))
    } else {
        Ok(CheckResult::UpToDate { current, latest: release.version })
    }
}

/// Downloads `release`, verifies its SHA-256 (when `SHA256SUMS.txt` is
/// published with the release) and size, and replaces the current installation
/// cleanly in place.
///
/// `reopen_files` are the currently open saved file paths to reopen in the
/// updated application after restarting.
pub fn download_and_apply(
    release: &ReleaseInfo,
    reopen_files: &[PathBuf],
    cancel: &AtomicBool,
    mut on_stage: impl FnMut(UpdateStage),
) -> Result<UpdateStage, String> {
    let target = InstallTarget::detect()?;
    if let InstallTarget::SourceBuild { ref exe } = target {
        return Err(format!(
            "This copy of k-pdf is running from a source build ({}). Update it with `git pull && cargo build --release --workspace`.",
            exe.display()
        ));
    }

    let staging = state_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("updates")
        .join(format!("v{}-{}", release.version, std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create update staging folder: {e}"))?;

    let archive_part = staging.join(format!("{}.part", release.asset.name));
    let archive_path = staging.join(&release.asset.name);

    on_stage(UpdateStage::Downloading { downloaded: 0, total: release.asset.size });
    download_file(&release.asset.url, &archive_part, release.asset.size, cancel, |dl, total| {
        on_stage(UpdateStage::Downloading { downloaded: dl, total });
    })
    .inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&staging);
    })?;

    if cancel.load(AtomicOrdering::Relaxed) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("Update cancelled.".into());
    }

    on_stage(UpdateStage::Verifying);
    let actual_size = std::fs::metadata(&archive_part).map(|m| m.len()).unwrap_or(0);
    if release.asset.size > 0 && actual_size != release.asset.size {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "Downloaded file size mismatch ({actual_size} bytes, expected {}).",
            release.asset.size
        ));
    }

    if let Some(sums_url) = &release.checksum_url {
        let sums_text = fetch_text(sums_url).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("Could not download SHA-256 checksums: {e}")
        })?;
        if let Some(expected_hex) = parse_sha256_sums(&sums_text, &release.asset.name) {
            let bytes = std::fs::read(&archive_part).map_err(|e| {
                let _ = std::fs::remove_dir_all(&staging);
                format!("Could not read downloaded update: {e}")
            })?;
            let actual_hex = sha256_hex(&bytes);
            if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(format!(
                    "SHA-256 verification failed for {} (expected {expected_hex}, got {actual_hex}).",
                    release.asset.name
                ));
            }
        }
    }

    std::fs::rename(&archive_part, &archive_path).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("Could not finalize downloaded archive: {e}")
    })?;

    on_stage(UpdateStage::Extracting);
    let result = match target {
        InstallTarget::LinuxPrefix { prefix, bin_dir, exe } => {
            apply_linux_update(&archive_path, &staging, Some((&prefix, &bin_dir)), &exe, &mut on_stage)
        }
        InstallTarget::PortableDir { dir, exe } => {
            if cfg!(windows) {
                apply_windows_update(&archive_path, &staging, &dir, &exe, reopen_files, &mut on_stage)
            } else {
                apply_linux_update(&archive_path, &staging, None, &exe, &mut on_stage)
            }
        }
        InstallTarget::MacAppBundle { app_bundle, exe } => {
            apply_macos_update(&archive_path, &staging, &app_bundle, &exe, reopen_files, &mut on_stage)
        }
        InstallTarget::SourceBuild { .. } => unreachable!(),
    };

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    if let Ok(ref stage) = result {
        on_stage(stage.clone());
    }
    result
}

/// Spawns the newly installed executable (reopening `files`) after an in-place
/// update (Linux or writable Windows install).
pub fn relaunch(exe: &Path, files: &[PathBuf]) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    for f in files {
        cmd.arg(f);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map_err(|e| format!("Updated successfully, but could not restart {}: {e}", exe.display()))?;
    Ok(())
}

/// Removes leftover `*.old` executable backups left next to the current binary
/// after a Windows in-place update. Call once on application startup.
pub fn cleanup_old_executables() {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(dir) = exe.parent() else { return };
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else { return };
    let dir = dir.to_path_buf();
    let prefix = format!("{name}.");
    if cleanup_old_executables_in(&dir, &prefix) {
        // Previous process may still be releasing its image lock for ~200 ms;
        // retry once on a background thread so the install folder stays clean.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let _ = cleanup_old_executables_in(&dir, &prefix);
        });
    }
}

/// Returns `true` if any matching `.old` file could not yet be removed.
fn cleanup_old_executables_in(dir: &Path, exe_dot_prefix: &str) -> bool {
    let mut any_remaining = false;
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let s = fname.to_string_lossy();
        if s.starts_with(exe_dot_prefix)
            && s.ends_with(".old")
            && std::fs::remove_file(entry.path()).is_err()
        {
            any_remaining = true;
        }
    }
    any_remaining
}

// ---------------------------------------------------------------------------
// Platform installers
// ---------------------------------------------------------------------------

fn apply_linux_update(
    archive: &Path,
    staging: &Path,
    prefix_install: Option<(&Path, &Path)>,
    exe: &Path,
    on_stage: &mut impl FnMut(UpdateStage),
) -> Result<UpdateStage, String> {
    let extract_dir = staging.join("extracted");
    std::fs::create_dir_all(&extract_dir).map_err(|e| format!("Could not create extract directory: {e}"))?;

    let status = Command::new("tar")
        .args(["-xzf"])
        .arg(archive)
        .arg("-C")
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .status()
        .map_err(|e| format!("Could not run `tar` to extract update: {e}"))?;
    if !status.success() {
        return Err(format!("Could not extract update archive (`tar` exited with {status})."));
    }

    let pkg_dir = find_extracted_root(&extract_dir, "k-pdf")
        .ok_or_else(|| "Update archive did not contain the k-pdf binary.".to_string())?;
    let new_viewer = pkg_dir.join("k-pdf");
    let new_cli = pkg_dir.join("k-pdf-cli");
    if !new_viewer.is_file() {
        return Err("Update archive is missing the k-pdf binary.".into());
    }

    on_stage(UpdateStage::Installing);
    let target_dir = prefix_install.map(|(_, bin)| bin).or_else(|| exe.parent()).ok_or("Could not determine install directory")?;

    if !is_dir_writable(target_dir) {
        // System-wide prefix (e.g. /usr/local): try pkexec with install.sh.
        if let Some((prefix, _)) = prefix_install
            && pkg_dir.join("install.sh").is_file()
        {
            let pkexec = Command::new("pkexec")
                .args(["env", &format!("PREFIX={}", prefix.display()), "sh"])
                .arg(pkg_dir.join("install.sh"))
                .status();
            match pkexec {
                Ok(st) if st.success() => {
                    let _ = std::fs::remove_dir_all(staging);
                    return Ok(UpdateStage::ReadyToRestart { relaunch_exe: exe.to_path_buf(), handoff_started: false });
                }
                _ => {
                    return Err(format!(
                        "Updating {} requires administrator permission. Run:\n  sudo PREFIX={} sh {}",
                        prefix.display(),
                        prefix.display(),
                        pkg_dir.join("install.sh").display()
                    ));
                }
            }
        }
        return Err(format!("No write permission in {}.", target_dir.display()));
    }

    // Determine whether we're running as k-pdf or k-pdf-cli and replace both atomically.
    let bin_dir = target_dir;
    atomic_replace_executable(&new_viewer, &bin_dir.join("k-pdf"))?;
    if new_cli.is_file() && (bin_dir.join("k-pdf-cli").exists() || prefix_install.is_some()) {
        atomic_replace_executable(&new_cli, &bin_dir.join("k-pdf-cli"))?;
    }

    if let Some((prefix, _)) = prefix_install {
        // Refresh icon, desktop entry, and bundled OCR models (without touching user models).
        let icon_src = pkg_dir.join("k-pdf.svg");
        let icon_dst = prefix.join("share/icons/hicolor/scalable/apps/k-pdf.svg");
        if icon_src.is_file()
            && let Some(p) = icon_dst.parent()
            && std::fs::create_dir_all(p).is_ok()
        {
            let _ = atomic_copy_file(&icon_src, &icon_dst, false);
        }
        let desktop_src = pkg_dir.join("k-pdf.desktop");
        let desktop_dst = prefix.join("share/applications/k-pdf.desktop");
        if desktop_src.is_file()
            && let Ok(text) = std::fs::read_to_string(&desktop_src)
            && let Some(p) = desktop_dst.parent()
            && std::fs::create_dir_all(p).is_ok()
        {
            let patched = text.replace("Exec=k-pdf ", &format!("Exec={} ", bin_dir.join("k-pdf").display()));
            let tmp = desktop_dst.with_extension(format!("desktop.new.{}", std::process::id()));
            if std::fs::write(&tmp, patched).is_ok() {
                let _ = std::fs::rename(&tmp, &desktop_dst);
            }
        }
        let models_src = pkg_dir.join("models");
        let models_dst = prefix.join("share/k-pdf/models");
        if models_src.is_dir() {
            let _ = sync_bundled_models(&models_src, &models_dst);
        }
    } else {
        // Portable Linux folder: update sibling bundled models and docs.
        let models_src = pkg_dir.join("models");
        if models_src.is_dir() {
            let _ = sync_bundled_models(&models_src, &bin_dir.join("models"));
        }
        for doc_name in ["README.md", "LICENSE-MIT", "LICENSE-APACHE", "install.sh", "k-pdf.desktop", "k-pdf.svg"] {
            let src = pkg_dir.join(doc_name);
            if src.is_file() {
                let _ = atomic_copy_file(&src, &bin_dir.join(doc_name), doc_name == "install.sh");
            }
        }
    }

    let _ = std::fs::remove_dir_all(staging);
    Ok(UpdateStage::ReadyToRestart { relaunch_exe: exe.to_path_buf(), handoff_started: false })
}

#[allow(unused_variables)]
fn apply_windows_update(
    archive: &Path,
    staging: &Path,
    install_dir: &Path,
    exe: &Path,
    reopen_files: &[PathBuf],
    on_stage: &mut impl FnMut(UpdateStage),
) -> Result<UpdateStage, String> {
    let extract_dir = staging.join("extracted");
    std::fs::create_dir_all(&extract_dir).map_err(|e| format!("Could not create extract directory: {e}"))?;

    // Windows 10 1803+ and Windows 11 ship `tar.exe` supporting `.zip`; fall back to PowerShell.
    let tar_ok = silent_command("tar")
        .args(["-xf"])
        .arg(archive)
        .arg("-C")
        .arg(&extract_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !tar_ok {
        let ps = silent_command("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    ps_escape(archive),
                    ps_escape(&extract_dir)
                ),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Could not extract Windows update zip: {e}"))?;
        if !ps.success() {
            return Err("Could not extract Windows update zip archive.".into());
        }
    }

    let pkg_dir = find_extracted_root(&extract_dir, "k-pdf.exe")
        .ok_or_else(|| "Update zip did not contain k-pdf.exe.".to_string())?;

    on_stage(UpdateStage::Installing);
    let pid = std::process::id();
    let writable = is_dir_writable(install_dir);

    // Preferred path on Windows: rename the running `k-pdf.exe` to `.old` and
    // copy the new binary + models directly in Rust — zero PowerShell scripts,
    // zero ExecutionPolicy/antivirus blocks, zero Wait-Process races. Windows
    // NTFS permits renaming a running `.exe` in the same directory; the new
    // process cleans up the `.old` file on startup via `cleanup_old_executables`.
    if writable && apply_windows_in_place(&pkg_dir, install_dir, exe, pid).is_ok() {
        let _ = std::fs::remove_dir_all(staging);
        return Ok(UpdateStage::ReadyToRestart { relaunch_exe: exe.to_path_buf(), handoff_started: false });
    }

    // Fallback path when the install folder requires UAC (e.g. Program Files)
    // or in-place rename was rejected by the filesystem.
    let script_path = std::env::temp_dir().join(format!("k-pdf-update-{pid}.ps1"));
    let log_path = state_dir().unwrap_or_else(std::env::temp_dir).join("update.log");
    let needs_uac = !writable;

    let script = build_windows_update_script(pid, &pkg_dir, install_dir, exe, staging, &log_path, reopen_files);
    std::fs::write(&script_path, script).map_err(|e| format!("Could not write Windows update helper: {e}"))?;

    if needs_uac {
        let mut cmd = Command::new("powershell");
        let runas_args = format!(
            "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"",
            ps_escape(&script_path)
        );
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &format!("Start-Process powershell -Verb RunAs -WindowStyle Hidden -ArgumentList '{runas_args}'"),
        ]);
        spawn_detached(&mut cmd).map_err(|e| format!("Could not start elevated updater: {e}"))?;
    } else {
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
            .arg(&script_path);
        spawn_detached(&mut cmd).map_err(|e| format!("Could not start updater helper: {e}"))?;
    }

    Ok(UpdateStage::ReadyToRestart { relaunch_exe: exe.to_path_buf(), handoff_started: true })
}

/// Replaces `exe` and all companion files (`k-pdf-cli.exe`, `models/`, docs)
/// directly in place on Windows by renaming the running `exe` to `<exe>.<pid>.old`
/// first. Rolls back cleanly if copying the new executable fails.
fn apply_windows_in_place(pkg_dir: &Path, install_dir: &Path, exe: &Path, pid: u32) -> Result<(), String> {
    let new_exe = pkg_dir.join("k-pdf.exe");
    if !new_exe.is_file() {
        return Err("Update zip did not contain k-pdf.exe.".into());
    }

    let mut backup_os = exe.as_os_str().to_os_string();
    backup_os.push(format!(".{pid}.old"));
    let backup = PathBuf::from(backup_os);
    let _ = std::fs::remove_file(&backup);

    let moved_old = if exe.is_file() {
        std::fs::rename(exe, &backup)
            .map_err(|e| format!("Could not move running executable aside: {e}"))?;
        true
    } else {
        false
    };

    if let Err(e) = std::fs::copy(&new_exe, exe) {
        let _ = std::fs::remove_file(exe);
        if moved_old {
            let _ = std::fs::rename(&backup, exe);
        }
        return Err(format!("Could not install new {}: {e}", exe.display()));
    }

    // Copy companion files (k-pdf-cli.exe, models/, README, licenses),
    // preserving any extra user-downloaded models already in `install_dir/models`.
    copy_tree_overwrite(pkg_dir, install_dir, Some("k-pdf.exe"))?;
    Ok(())
}

fn copy_tree_overwrite(src_dir: &Path, dst_dir: &Path, skip_top_file: Option<&str>) -> Result<(), String> {
    std::fs::create_dir_all(dst_dir)
        .map_err(|e| format!("Could not create {}: {e}", dst_dir.display()))?;
    let entries = std::fs::read_dir(src_dir)
        .map_err(|e| format!("Could not read {}: {e}", src_dir.display()))?;
    for entry in entries.flatten() {
        let src = entry.path();
        let name = entry.file_name();
        if let Some(skip) = skip_top_file
            && name.to_string_lossy().eq_ignore_ascii_case(skip)
        {
            continue;
        }
        let dst = dst_dir.join(&name);
        if src.is_dir() {
            copy_tree_overwrite(&src, &dst, None)?;
        } else if src.is_file() {
            // If an existing companion binary is busy (e.g. k-pdf-cli.exe),
            // try renaming it aside first before overwriting.
            if let Err(first_err) = std::fs::copy(&src, &dst) {
                let mut tmp_old = dst.as_os_str().to_os_string();
                tmp_old.push(".old");
                let tmp_old = PathBuf::from(tmp_old);
                let _ = std::fs::remove_file(&tmp_old);
                if std::fs::rename(&dst, &tmp_old).is_ok() {
                    if let Err(e) = std::fs::copy(&src, &dst) {
                        let _ = std::fs::rename(&tmp_old, &dst);
                        return Err(format!("Could not update {}: {e}", dst.display()));
                    }
                    let _ = std::fs::remove_file(&tmp_old);
                } else {
                    return Err(format!("Could not update {}: {first_err}", dst.display()));
                }
            }
        }
    }
    Ok(())
}

fn build_windows_update_script(
    pid: u32,
    pkg_dir: &Path,
    install_dir: &Path,
    exe: &Path,
    staging: &Path,
    log_path: &Path,
    reopen_files: &[PathBuf],
) -> String {
    // Wrap each reopened file path in double quotes inside single-quoted PS strings
    // so PowerShell 5.1 `Start-Process -ArgumentList` preserves spaces in paths.
    let reopen_args = if reopen_files.is_empty() {
        String::new()
    } else {
        let quoted: Vec<String> = reopen_files.iter().map(|p| format!("'\"{}\"'", ps_escape(p))).collect();
        format!(" -ArgumentList @({})", quoted.join(", "))
    };

    // Copy files individually with `.NET` `[System.IO.File]::Copy(..., $true)`
    // instead of `Copy-Item -Recurse` (which in PowerShell 5.1 fails or nests
    // `models\models` when `$dst\models` already exists) and retry briefly so
    // lingering antivirus/OS locks after process exit never trigger a rollback.
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $src = '{src}'\n\
         $dst = '{dst}'\n\
         $exe = '{exe}'\n\
         $bak = \"$exe.{pid}.old\"\n\
         $log = '{log}'\n\
         function Write-Log($msg) {{\n\
           try {{\n\
             $lp = Split-Path -Parent $log\n\
             if ($lp -and -not (Test-Path -LiteralPath $lp)) {{ [System.IO.Directory]::CreateDirectory($lp) | Out-Null }}\n\
             Add-Content -LiteralPath $log -Value ('[' + (Get-Date -Format 's') + '] ' + $msg) -ErrorAction SilentlyContinue\n\
           }} catch {{}}\n\
         }}\n\
         function Copy-WithRetry($from, $to) {{\n\
           $parent = Split-Path -Parent $to\n\
           if ($parent -and -not (Test-Path -LiteralPath $parent)) {{ [System.IO.Directory]::CreateDirectory($parent) | Out-Null }}\n\
           for ($i = 0; $i -lt 25; $i++) {{\n\
             try {{\n\
               [System.IO.File]::Copy($from, $to, $true)\n\
               return\n\
             }} catch {{\n\
               if ($i -eq 24) {{ throw }}\n\
               Start-Sleep -Milliseconds 250\n\
             }}\n\
           }}\n\
         }}\n\
         Write-Log \"Updating PID {pid}: $src -> $dst\"\n\
         try {{ Wait-Process -Id {pid} -Timeout 30 -ErrorAction SilentlyContinue }} catch {{}}\n\
         Start-Sleep -Milliseconds 400\n\
         try {{\n\
           if (Test-Path -LiteralPath $bak) {{ Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue }}\n\
           if (Test-Path -LiteralPath $exe) {{\n\
             for ($i = 0; $i -lt 25; $i++) {{\n\
               try {{\n\
                 [System.IO.File]::Move($exe, $bak)\n\
                 break\n\
               }} catch {{\n\
                 if ($i -eq 24) {{ throw }}\n\
                 Start-Sleep -Milliseconds 250\n\
               }}\n\
             }}\n\
           }}\n\
           $srcRoot = [System.IO.Path]::GetFullPath($src).TrimEnd('\\', '/')\n\
           foreach ($f in (Get-ChildItem -LiteralPath $srcRoot -Recurse -File)) {{\n\
             $rel = $f.FullName.Substring($srcRoot.Length).TrimStart('\\', '/')\n\
             if ($rel -ieq 'k-pdf.exe') {{ $target = $exe }} else {{ $target = Join-Path $dst $rel }}\n\
             Copy-WithRetry $f.FullName $target\n\
           }}\n\
           if (Test-Path -LiteralPath $bak) {{ Remove-Item -LiteralPath $bak -Force -ErrorAction SilentlyContinue }}\n\
           Write-Log 'Update applied successfully.'\n\
         }} catch {{\n\
           Write-Log ('Update failed: ' + $_.Exception.ToString())\n\
           if ((Test-Path -LiteralPath $bak) -and -not (Test-Path -LiteralPath $exe)) {{\n\
             try {{ [System.IO.File]::Move($bak, $exe) }} catch {{}}\n\
           }}\n\
           exit 1\n\
         }}\n\
         Remove-Item -LiteralPath '{staging}' -Recurse -Force -ErrorAction SilentlyContinue\n\
         Start-Process -FilePath $exe{reopen_args}\n\
         Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue\n",
        src = ps_escape(pkg_dir),
        dst = ps_escape(install_dir),
        exe = ps_escape(exe),
        log = ps_escape(log_path),
        staging = ps_escape(staging),
    )
}

#[allow(unused_variables)]
fn apply_macos_update(
    archive: &Path,
    staging: &Path,
    app_bundle: &Path,
    exe: &Path,
    reopen_files: &[PathBuf],
    on_stage: &mut impl FnMut(UpdateStage),
) -> Result<UpdateStage, String> {
    let mount_dir = staging.join("dmg-mount");
    std::fs::create_dir_all(&mount_dir).map_err(|e| format!("Could not create DMG mount directory: {e}"))?;

    let attach = Command::new("hdiutil")
        .args(["attach"])
        .arg(archive)
        .args(["-nobrowse", "-readonly", "-quiet", "-mountpoint"])
        .arg(&mount_dir)
        .status()
        .map_err(|e| format!("Could not run `hdiutil`: {e}"))?;
    if !attach.success() {
        return Err("Could not mount macOS update disk image.".into());
    }

    let dmg_app = mount_dir.join("k-pdf.app");
    if !dmg_app.is_dir() {
        let _ = Command::new("hdiutil").args(["detach"]).arg(&mount_dir).args(["-force", "-quiet"]).status();
        return Err("Update disk image did not contain k-pdf.app.".into());
    }

    on_stage(UpdateStage::Installing);
    let parent = app_bundle.parent().ok_or("Could not determine parent folder of k-pdf.app")?;
    if !is_dir_writable(parent) {
        let _ = Command::new("hdiutil").args(["detach"]).arg(&mount_dir).args(["-force", "-quiet"]).status();
        return Err(format!("No write permission in {}. Move k-pdf.app to a writable Applications folder.", parent.display()));
    }

    let pid = std::process::id();
    let staged_app = parent.join(format!(".k-pdf.app.new.{pid}"));
    let _ = std::fs::remove_dir_all(&staged_app);
    let copy_ok = Command::new("ditto")
        .arg(&dmg_app)
        .arg(&staged_app)
        .status()
        .is_ok_and(|s| s.success());
    let _ = Command::new("hdiutil").args(["detach"]).arg(&mount_dir).args(["-force", "-quiet"]).status();
    if !copy_ok {
        let _ = std::fs::remove_dir_all(&staged_app);
        return Err("Could not copy updated k-pdf.app into Applications.".into());
    }
    // Clear quarantine flag on the update the user explicitly approved.
    let _ = Command::new("xattr").args(["-dr", "com.apple.quarantine"]).arg(&staged_app).status();

    let backup_app = parent.join(format!(".k-pdf.app.old.{pid}"));
    let mut reopen_tail = String::new();
    if !reopen_files.is_empty() {
        reopen_tail.push_str(" --args");
        for f in reopen_files {
            reopen_tail.push(' ');
            reopen_tail.push_str(&sh_escape(f));
        }
    }
    let script = format!(
        "i=0; while kill -0 {pid} 2>/dev/null && [ $i -lt 100 ]; do sleep 0.2; i=$((i+1)); done\n\
         rm -rf {bak}\n\
         if mv {app} {bak} && mv {new} {app}; then\n\
           rm -rf {bak} {staging}\n\
           open -n {app}{reopen}\n\
         else\n\
           [ -d {bak} ] && [ ! -d {app} ] && mv {bak} {app}\n\
           rm -rf {new} {staging}\n\
         fi\n",
        app = sh_escape(app_bundle),
        bak = sh_escape(&backup_app),
        new = sh_escape(&staged_app),
        staging = sh_escape(staging),
        reopen = reopen_tail,
    );
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &script]);
    spawn_detached(&mut cmd).map_err(|e| format!("Could not start macOS update handoff: {e}"))?;

    Ok(UpdateStage::ReadyToRestart { relaunch_exe: exe.to_path_buf(), handoff_started: true })
}

// ---------------------------------------------------------------------------
// File / process / network helpers
// ---------------------------------------------------------------------------

fn find_extracted_root(dir: &Path, binary_name: &str) -> Option<PathBuf> {
    if dir.join(binary_name).is_file() {
        return Some(dir.to_path_buf());
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join(binary_name).is_file() {
            return Some(p);
        }
    }
    None
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".k-pdf-write-test-{}", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn atomic_replace_executable(src: &Path, dst: &Path) -> Result<(), String> {
    atomic_copy_file(src, dst, true)
}

fn atomic_copy_file(src: &Path, dst: &Path, executable: bool) -> Result<(), String> {
    let parent = dst.parent().ok_or_else(|| format!("Invalid destination path {}", dst.display()))?;
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".{name}.new.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(src, &tmp).map_err(|e| format!("Could not stage {}: {e}", dst.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("Could not set permissions on {}: {e}", dst.display()))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not replace {}: {e}", dst.display()));
    }
    Ok(())
}

fn sync_bundled_models(src_dir: &Path, dst_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst_dir)?;
    for entry in std::fs::read_dir(src_dir)?.flatten() {
        let src = entry.path();
        if src.is_file() {
            let dst = dst_dir.join(entry.file_name());
            let same_size = std::fs::metadata(&src).ok().map(|m| m.len()) == std::fs::metadata(&dst).ok().map(|m| m.len());
            if !same_size {
                let _ = atomic_copy_file(&src, &dst, false);
            }
        }
    }
    Ok(())
}

fn silent_command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn spawn_detached(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Note: CREATE_NO_WINDOW and DETACHED_PROCESS are mutually exclusive in
        // Win32 CreateProcessW; pair CREATE_NO_WINDOW with CREATE_NEW_PROCESS_GROUP.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
}

fn ps_escape(path: &Path) -> String {
    let raw = path.display().to_string();
    let cleaned = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    cleaned.replace('\'', "''")
}

fn sh_escape(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = crate::crypt::hash::sha256(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn fetch_text(url: &str) -> Result<String, String> {
    let ua = format!("k-pdf/{}", env!("CARGO_PKG_VERSION"));
    let curl = silent_command("curl")
        .args(["-fsSL", "--connect-timeout", "8", "--max-time", "20", "-H", "Accept: application/vnd.github+json", "-A", &ua, url])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match curl {
        Ok(out) if out.status.success() => String::from_utf8(out.stdout).map_err(|e| format!("Invalid UTF-8 response: {e}")),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() { format!("Update server request failed ({}).", out.status) } else { err })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let out = silent_command("wget")
                .args(["-qO-", "--timeout=15", "--header=Accept: application/vnd.github+json", &format!("--user-agent={ua}"), url])
                .stdin(Stdio::null())
                .output()
                .map_err(|_| "Could not check for updates: neither `curl` nor `wget` was found.".to_string())?;
            if out.status.success() {
                String::from_utf8(out.stdout).map_err(|e| format!("Invalid UTF-8 response: {e}"))
            } else {
                Err(format!("Update server request failed ({}).", out.status))
            }
        }
        Err(e) => Err(format!("Could not check for updates: {e}")),
    }
}

fn download_file(
    url: &str,
    dest: &Path,
    expected_total: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let ua = format!("k-pdf/{}", env!("CARGO_PKG_VERSION"));
    let _ = std::fs::remove_file(dest);
    let mut child = match silent_command("curl")
        .args(["-fsSL", "--retry", "2", "-A", &ua, "-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => silent_command("wget")
            .args(["-q", &format!("--user-agent={ua}"), "-O"])
            .arg(dest)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Could not download update: neither `curl` nor `wget` was found.".to_string())?,
        Err(e) => return Err(format!("Could not start `curl` to download update: {e}")),
    };

    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(dest);
            return Err("Update cancelled.".into());
        }
        let dl = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        on_progress(dl.min(expected_total.max(dl)), expected_total);
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = std::fs::remove_file(dest);
                    return Err(format!("Could not download update (downloader exited with {status})."));
                }
                let final_size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                on_progress(final_size, expected_total.max(final_size));
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(dest);
                return Err(format!("Download interrupted: {e}"));
            }
        }
    }
}

/// Parses a `SHA256SUMS.txt` file (`<hex>  <filename>`) for `target_name`.
pub fn parse_sha256_sums(text: &str, target_name: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let hex = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let base = name.rsplit('/').next().unwrap_or(name);
        if base == target_name && hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hex.to_ascii_lowercase());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser for GitHub Releases API
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        let Json::Obj(entries) = self else { return None };
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) if *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn parse(&mut self) -> Option<Json> {
        self.skip_ws();
        match *self.b.get(self.i)? {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => self.parse_str().map(Json::Str),
            b't' if self.b[self.i..].starts_with(b"true") => {
                self.i += 4;
                Some(Json::Bool(true))
            }
            b'f' if self.b[self.i..].starts_with(b"false") => {
                self.i += 5;
                Some(Json::Bool(false))
            }
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Some(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_num().map(Json::Num),
            _ => None,
        }
    }

    fn parse_obj(&mut self) -> Option<Json> {
        self.i += 1; // '{'
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b'}') {
                self.i += 1;
                return Some(Json::Obj(out));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.b.get(self.i) != Some(&b':') {
                return None;
            }
            self.i += 1;
            let val = self.parse()?;
            out.push((key, val));
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(Json::Obj(out));
                }
                _ => return None,
            }
        }
    }

    fn parse_arr(&mut self) -> Option<Json> {
        self.i += 1; // '['
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            if self.b.get(self.i) == Some(&b']') {
                self.i += 1;
                return Some(Json::Arr(out));
            }
            out.push(self.parse()?);
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Arr(out));
                }
                _ => return None,
            }
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'"' {
                self.i += 1;
                return Some(out);
            }
            if c == b'\\' {
                self.i += 1;
                let esc = *self.b.get(self.i)?;
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                        let code = u16::from_str_radix(hex, 16).ok()?;
                        self.i += 4;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.b.get(self.i..self.i + 2) == Some(b"\\u")
                            && let Some(low_bytes) = self.b.get(self.i + 2..self.i + 6)
                            && let Ok(low_hex) = std::str::from_utf8(low_bytes)
                            && let Ok(low) = u16::from_str_radix(low_hex, 16)
                            && (0xDC00..=0xDFFF).contains(&low)
                        {
                            self.i += 6;
                            let cp = 0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            if let Some(ch) = char::from_u32(cp) {
                                out.push(ch);
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                // Copy full UTF-8 scalar cleanly.
                let rest = std::str::from_utf8(&self.b[self.i..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.i += ch.len_utf8();
            }
        }
        None
    }

    fn parse_num(&mut self) -> Option<f64> {
        let start = self.i;
        while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok()
    }
}

/// Parses a GitHub Releases API JSON object and selects the release asset for
/// `platform_suffix`.
pub fn parse_github_release_json(json: &str, platform_suffix: &str) -> Result<ReleaseInfo, String> {
    let root = JsonParser { b: json.as_bytes(), i: 0 }
        .parse()
        .ok_or_else(|| "Could not parse GitHub release metadata.".to_string())?;
    if root.get("draft").and_then(Json::as_bool) == Some(true) {
        return Err("Latest release is a draft.".into());
    }
    let tag = root
        .get("tag_name")
        .and_then(Json::as_str)
        .ok_or_else(|| "GitHub release metadata is missing tag_name.".to_string())?
        .to_string();
    let version = Version::parse(&tag).ok_or_else(|| format!("Invalid release version tag '{tag}'."))?;
    let title = root
        .get("name")
        .and_then(Json::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("k-pdf {version}"));
    let notes = root.get("body").and_then(Json::as_str).unwrap_or("").trim().to_string();
    let html_url = root.get("html_url").and_then(Json::as_str).unwrap_or("").to_string();
    let published_at = root.get("published_at").and_then(Json::as_str).unwrap_or("").chars().take(10).collect();

    let assets = root
        .get("assets")
        .and_then(Json::as_arr)
        .ok_or_else(|| "GitHub release metadata has no assets.".to_string())?;

    let mut matched_asset: Option<ReleaseAsset> = None;
    let mut checksum_url: Option<String> = None;
    for a in assets {
        let Some(name) = a.get("name").and_then(Json::as_str) else { continue };
        let Some(url) = a.get("browser_download_url").and_then(Json::as_str) else { continue };
        let size = a.get("size").and_then(Json::as_u64).unwrap_or(0);
        if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
            checksum_url = Some(url.to_string());
        } else if name.ends_with(platform_suffix) {
            matched_asset = Some(ReleaseAsset { name: name.to_string(), url: url.to_string(), size });
        }
    }

    let asset = matched_asset.ok_or_else(|| {
        format!("Release {tag} does not include a download for this system (expected *{platform_suffix}).")
    })?;

    Ok(ReleaseInfo { version, tag, title, notes, html_url, published_at, asset, checksum_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing_and_ordering() {
        let v1 = Version::parse("v0.1.6").unwrap();
        let v2 = Version::parse("0.1.7").unwrap();
        let v3 = Version::parse("v0.2.0-rc.1").unwrap();
        let v4 = Version::parse("v0.2.0").unwrap();
        assert!(v1 < v2);
        assert!(v2 < v3);
        assert!(v3 < v4);
        assert_eq!(v2.to_string(), "0.1.7");
    }

    #[test]
    fn parses_github_release_and_checksums() {
        let json = r###"{
            "tag_name": "v0.2.0",
            "name": "k-pdf 0.2.0",
            "body": "## What's new\n- Self-updating\n- \"Fast\" colors",
            "html_url": "https://github.com/KabilanMA/k-pdf/releases/tag/v0.2.0",
            "published_at": "2026-12-31T12:00:00Z",
            "draft": false,
            "assets": [
                {"name": "k-pdf-0.2.0-linux-x86_64.tar.gz", "browser_download_url": "https://example.com/linux.tar.gz", "size": 12345678},
                {"name": "k-pdf-0.2.0-windows-x86_64.zip", "browser_download_url": "https://example.com/win.zip", "size": 13456789},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://example.com/SHA256SUMS.txt", "size": 256}
            ]
        }"###;
        let rel = parse_github_release_json(json, "-linux-x86_64.tar.gz").unwrap();
        assert_eq!(rel.version, Version::parse("0.2.0").unwrap());
        assert_eq!(rel.asset.name, "k-pdf-0.2.0-linux-x86_64.tar.gz");
        assert_eq!(rel.asset.size, 12345678);
        assert_eq!(rel.checksum_url.as_deref(), Some("https://example.com/SHA256SUMS.txt"));
        assert!(rel.notes.contains("\"Fast\" colors"));

        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  k-pdf-0.2.0-linux-x86_64.tar.gz\n";
        assert_eq!(
            parse_sha256_sums(sums, "k-pdf-0.2.0-linux-x86_64.tar.gz").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
    }

    #[test]
    fn settings_round_trip() {
        let s = UpdateSettings { auto_check: false, last_check: 1_700_000_000, skipped_version: Some("0.1.8".into()) };
        assert_eq!(UpdateSettings::parse(&s.serialize()), s);
    }

    #[test]
    fn classifies_install_targets() {
        assert!(matches!(
            InstallTarget::classify(Path::new("/home/user/k-pdf/target/release/k-pdf")).unwrap(),
            InstallTarget::SourceBuild { .. }
        ));
        assert!(matches!(
            InstallTarget::classify(Path::new("/home/user/.local/bin/k-pdf")).unwrap(),
            InstallTarget::LinuxPrefix { .. }
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_prefix_in_place_update_replaces_binaries_and_keeps_extra_files() {
        let root = std::env::temp_dir().join(format!("k-pdf-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let prefix = root.join("prefix");
        let bin = prefix.join("bin");
        let models = prefix.join("share/k-pdf/models");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(bin.join("k-pdf"), b"old-viewer").unwrap();
        std::fs::write(bin.join("k-pdf-cli"), b"old-cli").unwrap();
        std::fs::write(models.join("custom-user-model.onnx"), b"keep-me").unwrap();

        // Build a mock release archive matching packaging/linux/package.sh.
        let pkg_parent = root.join("build");
        let pkg = pkg_parent.join("k-pdf-0.9.9-linux-x86_64");
        std::fs::create_dir_all(pkg.join("models")).unwrap();
        std::fs::write(pkg.join("k-pdf"), b"new-viewer-v0.9.9").unwrap();
        std::fs::write(pkg.join("k-pdf-cli"), b"new-cli-v0.9.9").unwrap();
        std::fs::write(pkg.join("k-pdf.desktop"), b"[Desktop Entry]\nExec=k-pdf %F\n").unwrap();
        std::fs::write(pkg.join("k-pdf.svg"), b"<svg/>").unwrap();
        std::fs::write(pkg.join("models/text-detection.onnx"), b"new-det").unwrap();

        let archive = root.join("k-pdf-0.9.9-linux-x86_64.tar.gz");
        let status = Command::new("tar")
            .args(["-C"])
            .arg(&pkg_parent)
            .args(["-czf"])
            .arg(&archive)
            .arg("k-pdf-0.9.9-linux-x86_64")
            .status()
            .unwrap();
        assert!(status.success());

        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let exe = bin.join("k-pdf");
        let stage = apply_linux_update(&archive, &staging, Some((&prefix, &bin)), &exe, &mut |_| {}).unwrap();
        assert!(matches!(stage, UpdateStage::ReadyToRestart { handoff_started: false, .. }));

        assert_eq!(std::fs::read(bin.join("k-pdf")).unwrap(), b"new-viewer-v0.9.9");
        assert_eq!(std::fs::read(bin.join("k-pdf-cli")).unwrap(), b"new-cli-v0.9.9");
        assert_eq!(std::fs::read(models.join("text-detection.onnx")).unwrap(), b"new-det");
        assert_eq!(std::fs::read(models.join("custom-user-model.onnx")).unwrap(), b"keep-me");
        let desktop = std::fs::read_to_string(prefix.join("share/applications/k-pdf.desktop")).unwrap();
        assert!(desktop.contains(&format!("Exec={} %F", bin.join("k-pdf").display())));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn windows_update_script_copies_per_file_and_quotes_reopen_paths() {
        let script = build_windows_update_script(
            4242,
            Path::new(r"\\?\C:\Users\O'Brien\staging\k-pdf-1.0.1-windows-x86_64"),
            Path::new(r"C:\Program Files\k-pdf"),
            Path::new(r"C:\Program Files\k-pdf\k-pdf.exe"),
            Path::new(r"C:\Users\O'Brien\staging"),
            Path::new(r"C:\Users\O'Brien\AppData\Local\k-pdf\update.log"),
            &[PathBuf::from(r"C:\My Docs\paper one.pdf")],
        );
        assert!(!script.contains("Copy-Item"), "must copy files individually instead of Copy-Item -Recurse");
        assert!(script.contains("[System.IO.File]::Copy($from, $to, $true)"));
        assert!(script.contains("C:\\Users\\O''Brien\\staging\\k-pdf-1.0.1-windows-x86_64"));
        assert!(!script.contains(r"\\?\"));
        assert!(script.contains(r#"-ArgumentList @('"C:\My Docs\paper one.pdf"')"#));
    }

    #[test]
    fn windows_in_place_update_swaps_exe_updates_models_and_cleans_backup() {
        let root = std::env::temp_dir().join(format!("k-pdf-win-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("install");
        let pkg = root.join("pkg");
        std::fs::create_dir_all(install.join("models")).unwrap();
        std::fs::create_dir_all(pkg.join("models")).unwrap();

        std::fs::write(install.join("k-pdf.exe"), b"old-exe-v1.0.2").unwrap();
        std::fs::write(install.join("k-pdf-cli.exe"), b"old-cli-v1.0.2").unwrap();
        std::fs::write(install.join("models/text-detection.rten"), b"old-det").unwrap();
        std::fs::write(install.join("models/custom-user.onnx"), b"keep-user-model").unwrap();

        std::fs::write(pkg.join("k-pdf.exe"), b"new-exe-v1.0.4").unwrap();
        std::fs::write(pkg.join("k-pdf-cli.exe"), b"new-cli-v1.0.4").unwrap();
        std::fs::write(pkg.join("models/text-detection.rten"), b"new-det").unwrap();
        std::fs::write(pkg.join("README.md"), b"readme").unwrap();

        let exe = install.join("k-pdf.exe");
        apply_windows_in_place(&pkg, &install, &exe, 9999).unwrap();

        assert_eq!(std::fs::read(&exe).unwrap(), b"new-exe-v1.0.4");
        assert_eq!(std::fs::read(install.join("k-pdf.exe.9999.old")).unwrap(), b"old-exe-v1.0.2");
        assert_eq!(std::fs::read(install.join("k-pdf-cli.exe")).unwrap(), b"new-cli-v1.0.4");
        assert_eq!(std::fs::read(install.join("models/text-detection.rten")).unwrap(), b"new-det");
        assert_eq!(std::fs::read(install.join("models/custom-user.onnx")).unwrap(), b"keep-user-model");
        assert_eq!(std::fs::read(install.join("README.md")).unwrap(), b"readme");

        assert!(!cleanup_old_executables_in(&install, "k-pdf.exe."));
        assert!(!install.join("k-pdf.exe.9999.old").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
