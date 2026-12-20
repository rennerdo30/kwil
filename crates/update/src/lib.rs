//! Auto-update from GitHub Releases (owner wish KW-5, spec §7).
//!
//! - Network checks never run on the startup path: frontends call
//!   `spawn_background` after the first frame, at most once a day. Windows
//!   startup checks only the local update lock and recovery journal.
//! - Releases carry `kwil-<target>[.exe]`, Windows `.com`, and `SHA256SUMS`.
//!   Windows installs a verified pair with backups and journal recovery;
//!   other platforms replace one binary. An installed Windows copy also
//!   updates the version in its Installed apps entry. The running editor
//!   keeps running; the next start uses the new version. Unsaved work is
//!   never touched.
//! - Off when `KWIL_NO_UPDATE` is set, when a `kwil.no-update` file sits next
//!   to the executable (package managers, portable installs), in debug
//!   builds, and for version 0.0.0.
//! - The existing settings select stable or prerelease updates; the default
//!   follows the compiled version (prerelease builds follow prereleases).
//!   Drafts are never offered. Stable never installs a prerelease.
//!
//! Not yet: signature verification (needs a signing key from the owner,
//! KW-5).

use kwil_core_commands::settings::{Settings, UpdateChannel, UpdateSettings};
use serde::Deserialize;
#[cfg(not(windows))]
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(windows, test))]
mod installed;
#[cfg(any(windows, test))]
mod transaction;

/// Check the Windows update lock and recover an interrupted pair before any
/// CLI or frontend work. A repaired startup asks for a restart because the
/// Windows loader may already have mapped one of the interrupted images.
pub fn recover_on_startup() -> Result<(), Error> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        transaction::startup(exe.parent().ok_or_else(|| Error("executable has no folder".into()))?)?;
    }
    Ok(())
}

pub const REPO: &str = "rennerdo30/kwil";
pub const RELEASE_PAGE: &str = "https://github.com/rennerdo30/kwil/releases";
pub const BUNDLE_NAME: &str = "Kwil.app";
pub const BUNDLE_ID: &str = "dev.renner.kwil";
#[cfg(any(target_os = "macos", test))]
const TEAM_ID: &str = "73L5ZHST4Q";
const DOWNLOAD_PREFIX: &str = "https://github.com/rennerdo30/kwil/releases/download/";
const TARGET: &str = env!("KWIL_TARGET");
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_DOWNLOAD: u64 = 256 << 20;
const RELEASES_PER_PAGE: usize = 100;
const MAX_RELEASE_PAGES: usize = 10;
const MAX_METADATA: u64 = 8 << 20;

#[cfg(target_os = "macos")]
static BUNDLE_UPDATE_STAGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    /// Installed; takes effect on the next start.
    Installed(String),
    /// Downloaded and verified; finishes installing after this process exits.
    Staged(String),
}

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl<E: std::error::Error> From<E> for Error {
    fn from(e: E) -> Self {
        Error(e.to_string())
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// Name of this platform's bare-binary release asset.
pub fn asset_name() -> String {
    let ext = if TARGET.contains("windows") { ".exe" } else { "" };
    format!("kwil-{TARGET}{ext}")
}

/// Acceptable macOS `.app` bundle zip asset names in preference order for
/// `target` and `version`: architecture-specific first, universal fallback.
pub fn macos_bundle_asset_names(version: &str, target: &str) -> Vec<String> {
    match target {
        "aarch64-apple-darwin" => {
            vec![format!("kwil-{version}-macos-arm64.zip"), format!("kwil-{version}-macos-universal.zip")]
        }
        "x86_64-apple-darwin" => {
            vec![format!("kwil-{version}-macos-x64.zip"), format!("kwil-{version}-macos-universal.zip")]
        }
        _ => Vec::new(),
    }
}

#[cfg(any(target_os = "macos", test))]
fn pick_macos_bundle_asset(release: &Release, version: &str, target: &str) -> Option<(String, String)> {
    macos_bundle_asset_names(version, target).into_iter().find_map(|name| {
        release
            .assets
            .iter()
            .find(|a| a.name == name && a.browser_download_url.starts_with(DOWNLOAD_PREFIX))
            .map(|a| (name, a.browser_download_url.clone()))
    })
}

/// Whether `exe` sits directly in the Windows per-user setup folder
/// (`<LOCALAPPDATA>\Programs\Kwil`), compared case-insensitively.
pub fn is_windows_installed_at(exe: &Path, local_app_data: &Path) -> bool {
    let dir = local_app_data.join("Programs").join("Kwil");
    exe.parent().is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy()))
}

/// Returns the enclosing `Kwil.app` bundle path when `exe` is installed in
/// `/Applications/Kwil.app` or `<home>/Applications/Kwil.app`.
/// Refuses App Translocation paths and mounted `/Volumes` disk images.
pub fn macos_bundle_at(exe: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let s = exe.to_string_lossy();
    if s.contains("/AppTranslocation/") || s.starts_with("/Volumes/") {
        return None;
    }
    if exe.file_name().and_then(|n| n.to_str()) != Some("kwil") {
        return None;
    }
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let bundle = contents_dir.parent()?;
    if bundle.file_name().and_then(|n| n.to_str()) != Some(BUNDLE_NAME) {
        return None;
    }
    let parent = bundle.parent()?;
    let in_system_apps = parent == Path::new("/Applications");
    let in_user_apps = home.is_some_and(|h| parent == h.join("Applications"));
    (in_system_apps || in_user_apps).then(|| bundle.to_path_buf())
}

/// Whether `exe` resides inside any `.app/Contents/MacOS/` bundle directory.
#[cfg(any(target_os = "macos", test))]
fn is_inside_app_bundle(exe: &Path) -> bool {
    let Some(macos_dir) = exe.parent() else { return false };
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return false;
    }
    let Some(contents_dir) = macos_dir.parent() else { return false };
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return false;
    }
    contents_dir
        .parent()
        .and_then(|bundle| bundle.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app"))
}

/// Whether the running executable is an installed desktop copy
/// (`%LOCALAPPDATA%\Programs\Kwil` on Windows; `/Applications/Kwil.app` or
/// `~/Applications/Kwil.app` on macOS).
pub fn is_installed_copy() -> bool {
    #[cfg(windows)]
    {
        let (Ok(exe), Some(local)) = (std::env::current_exe(), std::env::var_os("LOCALAPPDATA")) else {
            return false;
        };
        is_windows_installed_at(&exe, Path::new(&local))
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(exe) = std::env::current_exe() else { return false };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        macos_bundle_at(&exe, home.as_deref()).is_some()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

/// Why updates are off for this process, if they are.
pub fn disabled_reason(current: &str) -> Option<&'static str> {
    if cfg!(debug_assertions) {
        return Some("debug build");
    }
    if current == "0.0.0" {
        return Some("development version");
    }
    if std::env::var_os("KWIL_NO_UPDATE").is_some() {
        return Some("KWIL_NO_UPDATE is set");
    }
    let marker = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("kwil.no-update")));
    if marker.is_some_and(|m| m.exists()) {
        return Some("kwil.no-update next to the executable");
    }
    None
}

/// Checks at most once per day on a background thread and reports an
/// installed update (or a failure) through `notify`. Silent when up to date.
pub fn spawn_background(current: &'static str, notify: impl Fn(String) + Send + 'static) {
    if disabled_reason(current).is_some() {
        return;
    }
    std::thread::spawn(move || {
        let settings = match load_update_settings() {
            Ok(settings) if settings.check => settings,
            Ok(_) => return,
            Err(error) => {
                notify(format!("Update check failed: {error}"));
                return;
            }
        };
        let stamp = state_dir().map(|d| {
            d.join(match settings.channel {
                UpdateChannel::Stable => "last-update-check",
                UpdateChannel::Prerelease => "last-prerelease-update-check",
            })
        });
        if let Some(s) = &stamp
            && !due(s)
        {
            return;
        }
        let result = check_and_install_with_settings(current, &settings);
        if should_record_check_stamp(&result)
            && let Some(s) = &stamp
        {
            if let Some(parent) = s.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = std::fs::write(s, now.to_string());
        }
        match result {
            Ok(Outcome::Installed(v)) => notify(format!("Updated to {v}; restart Kwil to use it")),
            Ok(Outcome::Staged(v)) => notify(format!("Update {v} staged; quit Kwil to finish installing")),
            Ok(Outcome::UpToDate) => {}
            Err(e) => notify(format!("Update check failed: {e}")),
        }
    });
}

static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// "Check for Updates" from a frontend: the check `kwil --update` runs, on a
/// background thread, one at a time. `notify` receives the outcome as a status
/// message. False when a check is already running (or no thread could start).
pub fn spawn_check(current: &'static str, notify: impl FnOnce(String) + Send + 'static) -> bool {
    use std::sync::atomic::Ordering::{AcqRel, Release};
    if CHECKING.swap(true, AcqRel) {
        return false;
    }
    let started = std::thread::Builder::new().name("kwil-update-check".into()).spawn(move || {
        let message = check_message(current);
        CHECKING.store(false, Release);
        notify(message);
    });
    if started.is_err() {
        CHECKING.store(false, Release);
    }
    started.is_ok()
}

/// Only record the daily check timestamp when the check completed without a
/// transient network, metadata, or checksum error.
fn should_record_check_stamp(result: &Result<Outcome, Error>) -> bool {
    result.is_ok()
}

/// The outcome of one explicit check as a status message. Blocking.
pub fn check_message(current: &str) -> String {
    if let Some(why) = disabled_reason(current) {
        return format!("Updates are off ({why})");
    }
    match check_and_install(current) {
        Ok(Outcome::UpToDate) => format!("Kwil {current} is up to date"),
        Ok(Outcome::Installed(version)) => format!("Updated to {version}; restart Kwil to use it"),
        Ok(Outcome::Staged(version)) => format!("Update {version} staged; quit Kwil to finish installing"),
        Err(error) => format!("Update check failed: {error}"),
    }
}

/// Checks GitHub for a newer release and installs it. Blocking; used by
/// `spawn_background` and by `kwil --update`.
pub fn check_and_install(current: &str) -> Result<Outcome, Error> {
    check_and_install_with_settings(current, &load_update_settings()?)
}

fn load_update_settings() -> Result<UpdateSettings, Error> {
    let path = Settings::path(&std::env::current_exe()?)?;
    Ok(Settings::load(&path)?.settings.update)
}

fn check_and_install_with_settings(current: &str, settings: &UpdateSettings) -> Result<Outcome, Error> {
    if !settings.check {
        return Err(Error("updates are off (update.check = false)".into()));
    }
    let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).build().new_agent();
    let ua = format!("kwil/{current}");
    let metadata_deadline = Instant::now() + Duration::from_secs(60);
    let release = find_release(current, settings.channel, |path| {
        let remaining = metadata_deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| Error("release metadata deadline expired".into()))?;
        let mut response = match agent
            .get(&format!("https://api.github.com/repos/{REPO}/{path}"))
            .header("User-Agent", &ua)
            .header("Accept", "application/vnd.github+json")
            .config()
            .timeout_global(Some(remaining))
            .build()
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(404)) if path == "releases/latest" => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let body = response.body_mut().with_config().limit(MAX_METADATA);
        let releases = if path == "releases/latest" { vec![body.read_json()?] } else { body.read_json()? };
        if Instant::now() >= metadata_deadline {
            return Err(Error("release metadata deadline expired".into()));
        }
        Ok(releases)
    })?;
    let Some(release) = release else {
        return Ok(Outcome::UpToDate);
    };
    let latest = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
    let url = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name && a.browser_download_url.starts_with(DOWNLOAD_PREFIX))
            .map(|a| a.browser_download_url.clone())
    };
    let sums_url = url("SHA256SUMS").ok_or_else(|| Error(format!("release {latest} has no SHA256SUMS")))?;

    let download = |u: &str, limit: u64| -> Result<Vec<u8>, Error> {
        Ok(agent.get(u).header("User-Agent", &ua).call()?.body_mut().with_config().limit(limit).read_to_vec()?)
    };

    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe()?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(target_app) = macos_bundle_at(&exe, home.as_deref()) {
            use std::sync::atomic::Ordering::AcqRel;
            let (bundle_asset, bundle_url) = pick_macos_bundle_asset(&release, latest, TARGET)
                .ok_or_else(|| Error(format!("release {latest} has no macOS app archive for {TARGET}")))?;
            let sums = String::from_utf8(download(&sums_url, MAX_METADATA)?)?;
            let expected = expected_sha256(&sums, &bundle_asset)
                .ok_or_else(|| Error(format!("SHA256SUMS lists no {bundle_asset}")))?;
            let bytes = download(&bundle_url, MAX_DOWNLOAD)?;
            let actual = hex(&Sha256::digest(&bytes));
            if actual != expected {
                return Err(Error(format!("checksum mismatch for {bundle_asset}: expected {expected}, got {actual}")));
            }
            if BUNDLE_UPDATE_STAGED.swap(true, AcqRel) {
                return Ok(Outcome::Staged(format!("v{latest}")));
            }
            if let Err(err) = macos::launch_bundle_update(&bytes, latest, &target_app, std::process::id(), false) {
                BUNDLE_UPDATE_STAGED.store(false, std::sync::atomic::Ordering::Release);
                return Err(err);
            }
            return Ok(Outcome::Staged(format!("v{latest}")));
        }
        if is_inside_app_bundle(&exe) {
            return Err(Error(format!(
                "Move {BUNDLE_NAME} into Applications to update automatically, or download Kwil v{latest} from {RELEASE_PAGE}"
            )));
        }
    }

    let want = asset_name();
    let bin_url = url(&want).ok_or_else(|| Error(format!("release {latest} has no {want}")))?;
    let sums = String::from_utf8(download(&sums_url, MAX_METADATA)?)?;
    let bytes = download(&bin_url, MAX_DOWNLOAD)?;
    #[cfg(windows)]
    {
        let console_name = want.trim_end_matches(".exe").to_owned() + ".com";
        let console_url = url(&console_name).ok_or_else(|| Error(format!("release {latest} has no {console_name}")))?;
        let console = download(&console_url, MAX_DOWNLOAD)?;
        let exe = std::env::current_exe()?;
        let name = exe.file_name().and_then(|v| v.to_str()).unwrap_or_default();
        if !name.eq_ignore_ascii_case("kwil.exe") && !name.eq_ignore_ascii_case("kwil.com") {
            return Err(Error("install the Windows pair as kwil.exe and kwil.com before updating".into()));
        }
        let dir = exe.parent().ok_or_else(|| Error("executable has no folder".into()))?;
        transaction::install(dir, [(&want, &bytes), (&console_name, &console)], &sums)?;
        // Best effort: the update itself is complete; only the version shown in
        // Installed apps would stay behind.
        if let Err(error) = installed::sync_version(dir, latest) {
            eprintln!("kwil: {error}");
        }
    }
    #[cfg(not(windows))]
    {
        let expected = expected_sha256(&sums, &want).ok_or_else(|| Error(format!("SHA256SUMS lists no {want}")))?;
        let actual = hex(&Sha256::digest(&bytes));
        if actual != expected {
            return Err(Error(format!("checksum mismatch for {want}: expected {expected}, got {actual}")));
        }
        install(&bytes)?;
    }
    Ok(Outcome::Installed(format!("v{latest}")))
}

#[cfg(not(windows))]
fn install(bytes: &[u8]) -> Result<(), Error> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| Error("executable has no folder".into()))?;
    install_into(dir, bytes, |tmp| self_replace::self_replace(tmp).map_err(Into::into))
}

#[cfg(any(not(windows), test))]
fn install_into(dir: &Path, bytes: &[u8], replace: impl FnOnce(&Path) -> Result<(), Error>) -> Result<(), Error> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let (tmp, mut file) = loop {
        let candidate =
            dir.join(format!(".kwil-update-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => break (TempFile(candidate), file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp.0, std::fs::Permissions::from_mode(0o755))?;
    }
    replace(&tmp.0)
}

#[cfg(any(target_os = "macos", test))]
const MACOS_APPLY_SCRIPT: &str = r#"#!/bin/sh
set -eu

OLD_PID="$1"
TARGET_APP="$2"
STAGED_APP="$3"
STAGE_ROOT="$4"
RELAUNCH="$5"
TARGET_VERSION="$6"
EXPECTED_TEAM_ID="$7"

PARENT="$(dirname "$TARGET_APP")"
BASE="$(basename "$TARGET_APP")"
NEW_APP="$PARENT/.${BASE}.new.$$"
BACKUP_APP="$PARENT/.${BASE}.backup.$$"
LOCK_DIR="$PARENT/.${BASE}.update.lock"
LOCK_HELD=0

cleanup_all() {
    rm -rf "$NEW_APP" "$BACKUP_APP" 2>/dev/null || true
    rm -rf "$STAGE_ROOT" 2>/dev/null || true
    if [ "$LOCK_HELD" = "1" ]; then
        rm -rf "$LOCK_DIR" 2>/dev/null || true
    fi
}
trap cleanup_all EXIT INT TERM

# Compare two X.Y.Z[-pre] versions. Returns 0 iff $1 > $2.
ver_is_newer() {
    new_v="${1#v}"
    old_v="${2#v}"
    new_v="${new_v%%+*}"
    old_v="${old_v%%+*}"
    new_core="${new_v%%-*}"
    old_core="${old_v%%-*}"
    new_pre=""
    old_pre=""
    case "$new_v" in *-*) new_pre="${new_v#*-}" ;; esac
    case "$old_v" in *-*) old_pre="${old_v#*-}" ;; esac

    IFS='.' read -r n1 n2 n3 <<EOF
$new_core
EOF
    IFS='.' read -r o1 o2 o3 <<EOF
$old_core
EOF
    for p in "$n1" "$n2" "$n3" "$o1" "$o2" "$o3"; do
        case "$p" in
            ''|*[!0-9]*) return 1 ;;
        esac
    done
    [ "$n1" -gt "$o1" ] && return 0
    [ "$n1" -lt "$o1" ] && return 1
    [ "$n2" -gt "$o2" ] && return 0
    [ "$n2" -lt "$o2" ] && return 1
    [ "$n3" -gt "$o3" ] && return 0
    [ "$n3" -lt "$o3" ] && return 1

    # Core versions are equal.
    [ -z "$new_pre" ] && [ -z "$old_pre" ] && return 1
    [ -z "$new_pre" ] && [ -n "$old_pre" ] && return 0
    [ -n "$new_pre" ] && [ -z "$old_pre" ] && return 1

    # Compare dot-separated prerelease identifiers.
    while [ -n "$new_pre" ] || [ -n "$old_pre" ]; do
        [ -z "$new_pre" ] && return 1
        [ -z "$old_pre" ] && return 0
        np="${new_pre%%.*}"
        op="${old_pre%%.*}"
        if [ "$np" = "$new_pre" ]; then new_pre=""; else new_pre="${new_pre#*.}"; fi
        if [ "$op" = "$old_pre" ]; then old_pre=""; else old_pre="${old_pre#*.}"; fi
        [ "$np" = "$op" ] && continue
        n_num=1; o_num=1
        case "$np" in ''|*[!0-9]*) n_num=0 ;; esac
        case "$op" in ''|*[!0-9]*) o_num=0 ;; esac
        if [ "$n_num" = "1" ] && [ "$o_num" = "1" ]; then
            [ "$np" -gt "$op" ] && return 0
            return 1
        elif [ "$n_num" = "1" ]; then
            return 1
        elif [ "$o_num" = "1" ]; then
            return 0
        else
            [ "$(printf '%s\n%s\n' "$np" "$op" | LC_ALL=C sort | tail -n 1)" = "$np" ] && return 0
            return 1
        fi
    done
    return 1
}

verify_signature() {
    app_path="$1"
    /usr/bin/codesign --verify --strict --deep "$app_path" >/dev/null 2>&1 || return 1
    if [ -n "$EXPECTED_TEAM_ID" ]; then
        details="$(/usr/bin/codesign -dv --verbose=4 "$app_path" 2>&1)" || return 1
        printf '%s\n' "$details" | grep -qx "TeamIdentifier=$EXPECTED_TEAM_ID" || return 1
        printf '%s\n' "$details" | grep -q '^Authority=Developer ID Application:' || return 1
    fi
    return 0
}

same_old_process() {
    kill -0 "$OLD_PID" 2>/dev/null || return 1
    if [ -n "$OLD_START" ]; then
        cur_start="$(ps -o lstart= -p "$OLD_PID" 2>/dev/null || true)"
        [ "$cur_start" = "$OLD_START" ] || return 1
    fi
    return 0
}

# Capture process start timestamp to detect PID reuse during waiting.
OLD_START="$(ps -o lstart= -p "$OLD_PID" 2>/dev/null || true)"

# Wait for the running app process to exit. Fast polling covers immediate exits
# (CLI --update or restart); when RELAUNCH=0 (background update while editing),
# wait with a hard 24h cap and exit early if PID identity changes.
i=0
while [ "$i" -lt 150 ]; do
    if ! same_old_process; then
        break
    fi
    sleep 0.2
    i=$((i + 1))
done
if same_old_process; then
    if [ "$RELAUNCH" = "1" ]; then
        exit 2
    fi
    j=0
    while [ "$j" -lt 43200 ] && same_old_process; do
        sleep 2
        j=$((j + 1))
    done
    if same_old_process; then
        exit 2
    fi
fi

# Cross-process lock so a stale background helper cannot race or overwrite a newer swap.
tries=0
while ! mkdir "$LOCK_DIR" 2>/dev/null; do
    if [ -f "$LOCK_DIR/pid" ]; then
        lock_pid="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
        if [ -n "$lock_pid" ] && ! kill -0 "$lock_pid" 2>/dev/null; then
            rm -rf "$LOCK_DIR" 2>/dev/null || true
            continue
        fi
    fi
    tries=$((tries + 1))
    if [ "$tries" -ge 30 ]; then
        exit 6
    fi
    sleep 0.2
done
LOCK_HELD=1
printf '%s\n' "$$" > "$LOCK_DIR/pid" 2>/dev/null || true

# Refuse to overwrite or downgrade a live/newer installation.
if [ -f "$TARGET_APP/Contents/Info.plist" ]; then
    installed_ver="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$TARGET_APP/Contents/Info.plist" 2>/dev/null || true)"
    if [ -n "$installed_ver" ] && ! ver_is_newer "$TARGET_VERSION" "$installed_ver"; then
        exit 7
    fi
fi

rm -rf "$NEW_APP" "$BACKUP_APP" 2>/dev/null || true

# Copy onto the same filesystem as TARGET_APP so mv is atomic.
if ! /usr/bin/ditto "$STAGED_APP" "$NEW_APP"; then
    exit 3
fi

# Re-verify the copied bundle signature before stripping quarantine or swapping.
if ! verify_signature "$NEW_APP"; then
    exit 8
fi

/usr/bin/xattr -dr com.apple.quarantine "$NEW_APP" 2>/dev/null || true

if [ -e "$TARGET_APP" ]; then
    if ! mv "$TARGET_APP" "$BACKUP_APP"; then
        exit 4
    fi
fi

if ! mv "$NEW_APP" "$TARGET_APP"; then
    if [ -e "$BACKUP_APP" ]; then
        mv "$BACKUP_APP" "$TARGET_APP" 2>/dev/null || true
    fi
    exit 5
fi

rm -rf "$BACKUP_APP" 2>/dev/null || true

if [ "$RELAUNCH" = "1" ]; then
    /usr/bin/open "$TARGET_APP" >/dev/null 2>&1 || true
fi
"#;

#[cfg(any(target_os = "macos", test))]
fn signature_details_match_team(details: &str, expected_team_id: &str) -> bool {
    let want_team = format!("TeamIdentifier={expected_team_id}");
    details.lines().any(|line| line.trim() == want_team)
        && details.lines().any(|line| line.trim_start().starts_with("Authority=Developer ID Application:"))
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{BUNDLE_ID, BUNDLE_NAME, Error, MACOS_APPLY_SCRIPT, TEAM_ID, hex, parse, signature_details_match_team};
    use sha2::{Digest, Sha256};
    use std::cmp::Ordering;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn check_writable(target_app: &Path) -> Result<(), Error> {
        let parent = target_app.parent().ok_or_else(|| Error("invalid app bundle location".into()))?;
        let probe = parent.join(format!(".kwil-update-probe-{}", std::process::id()));
        match std::fs::File::create(&probe) {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
                Ok(())
            }
            Err(e) => Err(Error(format!(
                "Cannot write to {}: {e}. Move {BUNDLE_NAME} into ~/Applications or update manually.",
                parent.display()
            ))),
        }
    }

    fn verify_bundle_signature(app_path: &Path, expected_team_id: Option<&str>) -> Result<(), Error> {
        let verify = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(app_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| Error(format!("could not run codesign: {e}")))?;
        if !verify.success() {
            return Err(Error("downloaded app bundle failed code signature verification".into()));
        }
        if let Some(team_id) = expected_team_id {
            let out = Command::new("/usr/bin/codesign")
                .args(["-dv", "--verbose=4"])
                .arg(app_path)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| Error(format!("could not inspect code signature: {e}")))?;
            if !out.status.success() {
                return Err(Error("could not inspect downloaded app bundle signature".into()));
            }
            let details = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            if !signature_details_match_team(&details, team_id) {
                return Err(Error(format!(
                    "downloaded app bundle is not signed by Developer ID Application team {team_id}"
                )));
            }
        }
        Ok(())
    }

    fn read_bundle_version(app_path: &Path) -> Option<String> {
        let plist = app_path.join("Contents/Info.plist");
        if !plist.is_file() {
            return None;
        }
        let out = Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", "Print :CFBundleShortVersionString"])
            .arg(&plist)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn launch_bundle_update(
        zip_bytes: &[u8],
        version: &str,
        target_app: &Path,
        wait_pid: u32,
        relaunch: bool,
    ) -> Result<PathBuf, Error> {
        launch_bundle_update_with_id(zip_bytes, version, target_app, wait_pid, relaunch, BUNDLE_ID, Some(TEAM_ID))
    }

    pub fn launch_bundle_update_with_id(
        zip_bytes: &[u8],
        version: &str,
        target_app: &Path,
        wait_pid: u32,
        relaunch: bool,
        expected_bundle_id: &str,
        expected_team_id: Option<&str>,
    ) -> Result<PathBuf, Error> {
        check_writable(target_app)?;
        let candidate_ver = parse(version.strip_prefix('v').unwrap_or(version))
            .ok_or_else(|| Error(format!("invalid update version {version:?}")))?;
        if let Some(installed) = read_bundle_version(target_app)
            && let Some(installed_ver) = parse(installed.strip_prefix('v').unwrap_or(&installed))
            && candidate_ver.cmp(&installed_ver) != Ordering::Greater
        {
            return Err(Error(format!(
                "refusing to replace installed Kwil {installed} with non-newer version {version}"
            )));
        }

        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let stage_root = std::env::temp_dir().join(format!("kwil-update-{}-{nonce}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&stage_root)
            .map_err(|e| Error(format!("could not create the download folder: {e}")))?;

        let cleanup_err = |e: Error| -> Error {
            let _ = std::fs::remove_dir_all(&stage_root);
            e
        };

        let zip_path = stage_root.join(format!("kwil-{version}-update.zip"));
        std::fs::write(&zip_path, zip_bytes)
            .map_err(|e| cleanup_err(Error(format!("could not save the update archive: {e}"))))?;
        let on_disk = std::fs::read(&zip_path).map_err(|e| cleanup_err(Error(e.to_string())))?;
        if hex(&Sha256::digest(&on_disk)) != hex(&Sha256::digest(zip_bytes)) {
            return Err(cleanup_err(Error("the saved update archive changed on disk, so it was not run".into())));
        }

        let extract_dir = stage_root.join("extract");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&extract_dir)
            .map_err(|e| cleanup_err(Error(format!("could not create extraction folder: {e}"))))?;
        let ditto = Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .arg(&zip_path)
            .arg(&extract_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| cleanup_err(Error(format!("could not run ditto: {e}"))))?;
        if !ditto.status.success() {
            return Err(cleanup_err(Error(format!("could not unpack update archive (ditto {})", ditto.status))));
        }

        let staged_app = extract_dir.join(BUNDLE_NAME);
        let meta = std::fs::symlink_metadata(&staged_app)
            .map_err(|_| cleanup_err(Error(format!("update archive did not contain {BUNDLE_NAME}"))))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(cleanup_err(Error(format!("update archive entry {BUNDLE_NAME} is not a valid app bundle"))));
        }

        let staged_exe = staged_app.join("Contents/MacOS/kwil");
        if !staged_exe.is_file() {
            return Err(cleanup_err(Error("update bundle is missing executable kwil".into())));
        }
        let plist = staged_app.join("Contents/Info.plist");
        if !plist.is_file() {
            return Err(cleanup_err(Error("update bundle is missing Info.plist".into())));
        }

        if !expected_bundle_id.is_empty() {
            let out = Command::new("/usr/libexec/PlistBuddy")
                .args(["-c", "Print :CFBundleIdentifier"])
                .arg(&plist)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map_err(|e| cleanup_err(Error(format!("could not inspect Info.plist: {e}"))))?;
            let got = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() || got != expected_bundle_id {
                return Err(cleanup_err(Error(format!(
                    "update bundle identifier {got:?} does not match expected {expected_bundle_id:?}"
                ))));
            }
        }

        verify_bundle_signature(&staged_app, expected_team_id).map_err(&cleanup_err)?;

        let script_path = stage_root.join("apply-update.sh");
        std::fs::write(&script_path, MACOS_APPLY_SCRIPT)
            .map_err(|e| cleanup_err(Error(format!("could not write updater helper: {e}"))))?;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| cleanup_err(Error(format!("could not set helper permissions: {e}"))))?;

        Command::new("/bin/sh")
            .arg(&script_path)
            .arg(wait_pid.to_string())
            .arg(target_app)
            .arg(&staged_app)
            .arg(&stage_root)
            .arg(if relaunch { "1" } else { "0" })
            .arg(version)
            .arg(expected_team_id.unwrap_or(""))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| cleanup_err(Error(format!("could not start updater helper: {e}"))))?;

        Ok(zip_path)
    }
}

// List order is publication order, not version order. Scan bounded pages and
// refuse an incomplete scan rather than installing an arbitrary older result.
fn find_release(
    current: &str,
    channel: UpdateChannel,
    mut fetch: impl FnMut(&str) -> Result<Vec<Release>, Error>,
) -> Result<Option<Release>, Error> {
    let current = parse(current).ok_or_else(|| Error("invalid current update version".into()))?;
    let mut best: Option<Release> = None;
    for page in 1..=MAX_RELEASE_PAGES {
        let releases = fetch(&match channel {
            UpdateChannel::Stable => "releases/latest".into(),
            UpdateChannel::Prerelease => format!("releases?per_page={RELEASES_PER_PAGE}&page={page}"),
        })?;
        let complete = channel == UpdateChannel::Stable || releases.len() < RELEASES_PER_PAGE;
        if releases.len() > RELEASES_PER_PAGE {
            return Err(Error("release page exceeds its requested limit".into()));
        }
        for release in releases {
            let tag = release.tag_name.strip_prefix('v').unwrap_or(&release.tag_name);
            let Some(version) = parse(tag) else { continue };
            if release.draft
                || release.prerelease != version.pre.is_some()
                || channel == UpdateChannel::Stable && release.prerelease
                || version.cmp(&current) != Ordering::Greater
            {
                continue;
            }
            if best.as_ref().is_none_or(|old| {
                let old_tag = old.tag_name.strip_prefix('v').unwrap_or(&old.tag_name);
                version.cmp(&parse(old_tag).expect("selected valid release")) == Ordering::Greater
            }) {
                best = Some(release);
            }
        }
        if complete {
            return Ok(best);
        }
    }
    Err(Error("release history exceeds the bounded update scan".into()))
}

/// Stable-channel comparison. A beta current version can advance to stable;
/// a prerelease candidate requires the explicit prerelease channel.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse(latest), parse(current)) {
        (Some(l), Some(c)) => l.pre.is_none() && l.cmp(&c) == Ordering::Greater,
        _ => false,
    }
}

#[derive(Debug)]
struct Version<'a> {
    core: (u64, u64, u64),
    pre: Option<&'a str>,
}

impl Version<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| match (self.pre, other.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => {
                let mut a = a.split('.');
                let mut b = b.split('.');
                loop {
                    let order = match (a.next(), b.next()) {
                        (None, None) => return Ordering::Equal,
                        (None, Some(_)) => return Ordering::Less,
                        (Some(_), None) => return Ordering::Greater,
                        (Some(x), Some(y)) => match (numeric(x), numeric(y)) {
                            (true, true) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            (false, false) => x.cmp(y),
                        },
                    };
                    if order != Ordering::Equal {
                        return order;
                    }
                }
            }
        })
    }
}

fn numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

fn identifiers(s: &str, prerelease: bool) -> bool {
    s.split('.').all(|id| {
        !id.is_empty()
            && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !(prerelease && numeric(id) && id.len() > 1 && id.starts_with('0'))
    })
}

fn parse(v: &str) -> Option<Version<'_>> {
    if v.len() > 256 {
        return None;
    }
    let base = if let Some((base, build)) = v.split_once('+') {
        if !identifiers(build, false) {
            return None;
        }
        base
    } else {
        v
    };
    let (core, pre) = if let Some((core, pre)) = base.split_once('-') {
        if !identifiers(pre, true) {
            return None;
        }
        (core, Some(pre))
    } else {
        (base, None)
    };
    let mut it = core.split('.');
    let mut number = || {
        let s = it.next()?;
        if !numeric(s) || s.len() > 1 && s.starts_with('0') {
            return None;
        }
        s.parse::<u64>().ok()
    };
    let core = (number()?, number()?, number()?);
    it.next().is_none().then_some(Version { core, pre })
}

/// Finds `name` in a `sha256sum`-style file (`<hex>  <name>` or `<hex> *<name>`).
pub fn expected_sha256(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn due(stamp: &Path) -> bool {
    let Ok(s) = std::fs::read_to_string(stamp) else { return true };
    let Ok(last) = s.trim().parse::<u64>() else { return true };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    now.saturating_sub(last) >= CHECK_INTERVAL.as_secs()
}

/// Per-user state folder: `%LOCALAPPDATA%\kwil`, `~/Library/Caches/kwil` or
/// `$XDG_CACHE_HOME/kwil` (`~/.cache/kwil`).
fn state_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        env("HOME")?.join("Library/Caches")
    } else {
        env("XDG_CACHE_HOME").or_else(|| Some(env("HOME")?.join(".cache")))?
    };
    Some(base.join("kwil"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_and_skip_prereleases() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("0.2.0-beta", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(is_newer("0.1.0", "0.1.0-beta.10"));
        assert!(!is_newer("0.1.0-beta.11", "0.1.0-beta.10"));
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Release {
        Release { tag_name: tag.into(), draft, prerelease, assets: Vec::new() }
    }

    #[test]
    fn semver_precedence_and_malformed_versions() {
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in ordered.windows(2) {
            assert_eq!(parse(pair[0]).unwrap().cmp(&parse(pair[1]).unwrap()), Ordering::Less);
        }
        assert_eq!(parse("1.0.0+build.2").unwrap().cmp(&parse("1.0.0+build.1").unwrap()), Ordering::Equal);
        assert_eq!(
            parse("1.0.0-beta.999999999999999999999999").unwrap().cmp(&parse("1.0.0-beta.10").unwrap()),
            Ordering::Greater
        );
        for bad in [
            "",
            "v1.0.0",
            "01.0.0",
            "1.0",
            "1.0.0.1",
            "1.0.0-01",
            "1.0.0-",
            "1.0.0+",
            "1.0.0+a+b",
            "1.0.0-beta..1",
            "1.0.0-beta_1",
            "1.0.0\n",
            "+1.0.0",
            "18446744073709551616.0.0",
        ] {
            assert!(parse(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn stable_channel_rejects_drafts_prereleases_and_inconsistent_labels() {
        for candidate in [
            release("v2.0.0", true, false),
            release("v2.0.0-beta.1", false, true),
            release("v2.0.0-beta.1", false, false),
            release("v2.0.0", false, true),
        ] {
            let mut candidate = Some(candidate);
            assert!(
                find_release("1.0.0", UpdateChannel::Stable, |path| {
                    assert_eq!(path, "releases/latest");
                    Ok(vec![candidate.take().expect("one fetch")])
                })
                .unwrap()
                .is_none()
            );
        }
        let found = find_release("1.0.0-beta.1", UpdateChannel::Stable, |_| Ok(vec![release("v1.0.0", false, false)]))
            .unwrap()
            .unwrap();
        assert_eq!(found.tag_name, "v1.0.0");
        assert!(find_release("1.0.0", UpdateChannel::Stable, |_| Ok(Vec::new())).unwrap().is_none());
    }

    #[test]
    fn prerelease_channel_uses_version_order_across_pages_then_graduates() {
        let mut pages = 0;
        let found = find_release("0.1.0-beta.9", UpdateChannel::Prerelease, |path| {
            pages += 1;
            assert_eq!(path, format!("releases?per_page=100&page={pages}"));
            if pages == 1 {
                let mut releases = (0..99).map(|_| release("v0.1.0-beta.2", false, true)).collect::<Vec<_>>();
                releases.push(release("v0.1.0-beta.10", false, true));
                Ok(releases)
            } else {
                Ok(vec![
                    release("v0.1.0-beta.99", true, true),
                    release("v0.1.0-beta.11", false, true),
                    release("v0.1.0", false, false),
                ])
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(pages, 2);
        assert_eq!(found.tag_name, "v0.1.0");
        let found = find_release("0.1.0-beta.9", UpdateChannel::Prerelease, |_| {
            Ok(vec![release("v0.1.0-beta.10", false, true), release("v0.1.0-beta.2", false, true)])
        })
        .unwrap()
        .unwrap();
        assert_eq!(found.tag_name, "v0.1.0-beta.10");
        assert!(
            find_release("0.1.0", UpdateChannel::Prerelease, |_| Ok(vec![release("v0.1.0-beta.99", false, true)]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn incomplete_scan_and_fetch_failures_never_select_an_update() {
        let mut calls = 0;
        let error = find_release("0.1.0", UpdateChannel::Prerelease, |_| {
            calls += 1;
            Ok((0..100).map(|_| release("v1.0.0", false, false)).collect())
        })
        .err()
        .unwrap();
        assert_eq!(calls, MAX_RELEASE_PAGES);
        assert!(error.0.contains("bounded update scan"));
        let error =
            find_release("0.1.0", UpdateChannel::Prerelease, |_| Err(Error("fetch failed".into()))).err().unwrap();
        assert_eq!(error.0, "fetch failed");
        assert!(
            find_release("invalid", UpdateChannel::Prerelease, |_| panic!("invalid current version must not fetch"))
                .is_err()
        );
    }

    #[test]
    fn existing_settings_control_network_admission_and_channel() {
        let disabled = Settings::parse("[update]\ncheck = false\nchannel = 'prerelease'\n").unwrap().settings.update;
        assert_eq!(disabled.channel, UpdateChannel::Prerelease);
        assert_eq!(
            check_and_install_with_settings("0.1.0-beta.1", &disabled).unwrap_err().0,
            "updates are off (update.check = false)"
        );
        let defaults = Settings::parse("").unwrap().settings.update;
        assert!(defaults.check);
        assert_eq!(defaults.channel, UpdateChannel::default());
        let stable = Settings::parse("[update]\nchannel = 'stable'\n").unwrap().settings.update;
        assert_eq!(stable.channel, UpdateChannel::Stable);
    }

    #[test]
    fn checksum_lookup_matches_exact_names() {
        let sums = "AB12  kwil-x86_64-pc-windows-msvc.exe\ncd34 *kwil-x86_64-unknown-linux-gnu\nef56  kwil-0.2.0-macos-arm64.zip\n";
        assert_eq!(expected_sha256(sums, "kwil-x86_64-pc-windows-msvc.exe").as_deref(), Some("ab12"));
        assert_eq!(expected_sha256(sums, "kwil-x86_64-unknown-linux-gnu").as_deref(), Some("cd34"));
        assert_eq!(expected_sha256(sums, "kwil-0.2.0-macos-arm64.zip").as_deref(), Some("ef56"));
        assert_eq!(expected_sha256(sums, "kwil-x86_64"), None);
    }

    #[test]
    fn macos_bundle_asset_selection_prefers_arch_with_universal_fallback() {
        assert_eq!(
            macos_bundle_asset_names("0.2.0", "aarch64-apple-darwin"),
            vec!["kwil-0.2.0-macos-arm64.zip", "kwil-0.2.0-macos-universal.zip"]
        );
        assert_eq!(
            macos_bundle_asset_names("0.2.0", "x86_64-apple-darwin"),
            vec!["kwil-0.2.0-macos-x64.zip", "kwil-0.2.0-macos-universal.zip"]
        );
        assert!(macos_bundle_asset_names("0.2.0", "x86_64-unknown-linux-gnu").is_empty());

        let rel = Release {
            tag_name: "v0.2.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![
                Asset {
                    name: "kwil-0.2.0-macos-arm64.zip".into(),
                    browser_download_url: format!("{DOWNLOAD_PREFIX}v0.2.0/kwil-0.2.0-macos-arm64.zip"),
                },
                Asset {
                    name: "kwil-0.2.0-macos-universal.zip".into(),
                    browser_download_url: format!("{DOWNLOAD_PREFIX}v0.2.0/kwil-0.2.0-macos-universal.zip"),
                },
                Asset {
                    name: "kwil-0.2.0-macos-x64.zip".into(),
                    browser_download_url: "https://evil.example/kwil-0.2.0-macos-x64.zip".into(),
                },
            ],
        };
        let arm = pick_macos_bundle_asset(&rel, "0.2.0", "aarch64-apple-darwin").unwrap();
        assert_eq!(arm.0, "kwil-0.2.0-macos-arm64.zip");
        // Foreign x64 URL is refused, so x64 falls back to the repository's universal zip.
        let x64 = pick_macos_bundle_asset(&rel, "0.2.0", "x86_64-apple-darwin").unwrap();
        assert_eq!(x64.0, "kwil-0.2.0-macos-universal.zip");
    }

    #[test]
    fn installed_copy_detection_for_windows_and_macos() {
        let local = Path::new(r"C:\Users\alice\AppData\Local");
        let dir = local.join("Programs").join("Kwil");
        assert!(is_windows_installed_at(&dir.join("kwil.exe"), local));
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase()).join("kwil.exe");
        assert!(is_windows_installed_at(&upper, local), "Windows paths compare case-insensitively");
        assert!(!is_windows_installed_at(&dir.join("sub").join("kwil.exe"), local));
        assert!(!is_windows_installed_at(Path::new(r"C:\tools\kwil.exe"), local));

        let home = Path::new("/Users/alice");
        assert_eq!(
            macos_bundle_at(Path::new("/Applications/Kwil.app/Contents/MacOS/kwil"), Some(home)),
            Some(PathBuf::from("/Applications/Kwil.app"))
        );
        assert_eq!(
            macos_bundle_at(Path::new("/Users/alice/Applications/Kwil.app/Contents/MacOS/kwil"), Some(home)),
            Some(PathBuf::from("/Users/alice/Applications/Kwil.app"))
        );
        for non_installed in [
            "/Users/alice/Downloads/Kwil.app/Contents/MacOS/kwil",
            "/Volumes/Kwil 0.1.0/Kwil.app/Contents/MacOS/kwil",
            "/private/var/folders/xx/AppTranslocation/1234/d/Kwil.app/Contents/MacOS/kwil",
            "/Users/alice/Development/kwil/target/release/kwil",
            "/Applications/Other.app/Contents/MacOS/kwil",
        ] {
            assert_eq!(
                macos_bundle_at(Path::new(non_installed), Some(home)),
                None,
                "{non_installed} must not be treated as an installed bundle"
            );
        }
        assert!(is_inside_app_bundle(Path::new("/Users/alice/Downloads/Kwil.app/Contents/MacOS/kwil")));
        assert!(!is_inside_app_bundle(Path::new("/Users/alice/.local/share/kwil/v0.1.0/kwil")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_bundle_self_update_swaps_atomically_after_process_exits() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        // Avoid spawning child processes while transaction tests hold flock()
        // descriptors: forked children briefly inherit FDs before exec on macOS.
        let _gate = transaction::FORK_LOCK_GATE.write().unwrap_or_else(|e| e.into_inner());

        let root = std::env::temp_dir().join(format!("kwil-update-macos-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps = root.join("Applications");
        let src_dir = root.join("src");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let make_app = |dest: &Path, marker: &str, bundle_id: &str| {
            let macos_dir = dest.join("Contents/MacOS");
            std::fs::create_dir_all(&macos_dir).unwrap();
            let exe = macos_dir.join("kwil");
            std::fs::write(&exe, format!("#!/bin/sh\necho {marker}\n")).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(
                dest.join("Contents/Info.plist"),
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>kwil</string>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleName</key><string>Kwil</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{marker}</string>
</dict></plist>"#
                ),
            )
            .unwrap();
            assert!(
                Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(dest)
                    .status()
                    .unwrap()
                    .success()
            );
        };

        let target_app = apps.join("Kwil.app");
        make_app(&target_app, "1.0.0", BUNDLE_ID);

        let new_app = src_dir.join("Kwil.app");
        make_app(&new_app, "2.0.0", BUNDLE_ID);

        let zip_path = root.join("kwil-2.0.0-macos-arm64.zip");
        assert!(
            Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
                .arg(&new_app)
                .arg(&zip_path)
                .status()
                .unwrap()
                .success()
        );
        let zip_bytes = std::fs::read(&zip_path).unwrap();

        // Wrong bundle ID must be rejected before swapping anything.
        assert!(
            macos::launch_bundle_update_with_id(
                &zip_bytes,
                "2.0.0",
                &target_app,
                std::process::id(),
                false,
                "dev.renner.other",
                None
            )
            .is_err()
        );

        // Non-newer version must be rejected before swapping anything.
        assert!(
            macos::launch_bundle_update_with_id(
                &zip_bytes,
                "1.0.0",
                &target_app,
                std::process::id(),
                false,
                BUNDLE_ID,
                None
            )
            .is_err()
        );

        // Spawn a short-lived dummy process that exits after 0.3s, simulating Kwil closing.
        let mut child = Command::new("/bin/sleep").arg("0.3").spawn().unwrap();
        let pid = child.id();
        macos::launch_bundle_update_with_id(&zip_bytes, "2.0.0", &target_app, pid, false, BUNDLE_ID, None).unwrap();
        let _ = child.wait();

        // Poll up to 5s for the detached swap helper to finish replacing the bundle.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut swapped = false;
        while std::time::Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(target_app.join("Contents/MacOS/kwil"))
                && text.contains("2.0.0")
            {
                swapped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(swapped, "macOS updater helper did not replace Kwil.app");
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--deep"])
                .arg(&target_app)
                .status()
                .unwrap()
                .success()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updater_hardening_invariants() {
        assert!(should_record_check_stamp(&Ok(Outcome::UpToDate)));
        assert!(should_record_check_stamp(&Ok(Outcome::Installed("v1.0.0".into()))));
        assert!(should_record_check_stamp(&Ok(Outcome::Staged("v1.0.0".into()))));
        assert!(!should_record_check_stamp(&Err(Error("network timeout".into()))));

        let valid = format!(
            "Identifier=dev.renner.kwil\nAuthority=Developer ID Application: Example ({TEAM_ID})\nTeamIdentifier={TEAM_ID}\n"
        );
        assert!(signature_details_match_team(&valid, TEAM_ID));
        assert!(!signature_details_match_team(
            &format!("Identifier=dev.renner.kwil\nSignature=adhoc\nTeamIdentifier={TEAM_ID}\n"),
            TEAM_ID
        ));
        assert!(!signature_details_match_team(
            "Identifier=dev.renner.kwil\nAuthority=Developer ID Application: Other (OTHERTEAM1)\nTeamIdentifier=OTHERTEAM1\n",
            TEAM_ID
        ));

        // Ensure apply script locks, checks version, bounds wait, re-verifies after ditto,
        // and only strips quarantine after verification succeeds.
        assert!(MACOS_APPLY_SCRIPT.contains("LOCK_DIR="));
        assert!(MACOS_APPLY_SCRIPT.contains("ver_is_newer"));
        assert!(MACOS_APPLY_SCRIPT.contains("same_old_process"));
        assert!(MACOS_APPLY_SCRIPT.contains("43200"));
        assert!(MACOS_APPLY_SCRIPT.contains("TeamIdentifier=$EXPECTED_TEAM_ID"));
        assert!(MACOS_APPLY_SCRIPT.contains("Authority=Developer ID Application:"));
        let ditto_pos = MACOS_APPLY_SCRIPT.find("/usr/bin/ditto \"$STAGED_APP\" \"$NEW_APP\"").unwrap();
        let verify_pos = MACOS_APPLY_SCRIPT.find("verify_signature \"$NEW_APP\"").unwrap();
        let xattr_pos = MACOS_APPLY_SCRIPT.find("/usr/bin/xattr -dr com.apple.quarantine \"$NEW_APP\"").unwrap();
        assert!(ditto_pos < verify_pos && verify_pos < xattr_pos);

        // Single-binary staging cleans up temp files on failure.
        let root = std::env::temp_dir().join(format!("kwil-install-into-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let err = install_into(&root, b"binary-bytes", |tmp| {
            assert_eq!(std::fs::read(tmp).unwrap(), b"binary-bytes");
            Err(Error("replace failed".into()))
        });
        assert!(err.is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "temp file must be cleaned up on failure");
        let _ = std::fs::remove_dir_all(&root);
    }
}
