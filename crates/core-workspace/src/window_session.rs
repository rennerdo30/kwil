//! Worker-only per-window storage. The primary keeps the legacy root in place;
//! secondary windows have disjoint document IDs/journals under `windows/`.
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

const MAX_WINDOWS: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WindowSession {
    #[default]
    Primary,
    New,
    Restore(String),
}

pub fn valid_window_id(id: &str) -> bool {
    id.starts_with("window-")
        && id.len() <= 96
        && id[7..].bytes().all(|c| c.is_ascii_digit() || c == b'-')
        && id.len() > 7
}

pub struct WindowClaim {
    root: PathBuf,
    ownership: File,
}
impl WindowClaim {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn into_parts(self) -> (PathBuf, File) {
        (self.root, self.ownership)
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        match fs::symlink_metadata(path) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
            }
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Recovery directory must be a real directory, not a symlink",
            ));
        }
        let euid = unsafe { geteuid() };
        if meta.uid() != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Recovery directory must be owned by the current user",
            ));
        }
        if meta.mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            let recheck = fs::symlink_metadata(path)?;
            if recheck.file_type().is_symlink()
                || !recheck.is_dir()
                || recheck.uid() != euid
                || recheck.mode() & 0o077 != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Recovery directory must have private (0700) permissions",
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)
}

fn lock(root: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let ownership = options.open(root.join("workspace.lock"))?;
    ownership.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(ownership)
}

/// Claims ownership before metadata or journals may be read, replaced or resumed.
/// Existing primary data is used in place; no migration moves or deletes it.
pub fn claim_window(base: &Path, window: &WindowSession) -> io::Result<WindowClaim> {
    if !base.is_absolute() {
        return Err(io::Error::other("Recovery directory must be absolute"));
    }
    private_directory(base)?;
    let root = match window {
        WindowSession::Primary => base.to_owned(),
        WindowSession::New => {
            let parent = base.join("windows");
            private_directory(&parent)?;
            // Bound enumeration; never evict an old window to make room.
            if window_ids(base)?.len() >= MAX_WINDOWS {
                return Err(io::Error::other("Saved window limit reached"));
            }
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos();
            let id = format!(
                "window-{nonce}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let root = parent.join(id);
            // create_new semantics: never adopt a pre-existing window.
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&root)?;
            }
            #[cfg(not(unix))]
            fs::create_dir(&root)?;
            root
        }
        WindowSession::Restore(id) => {
            if !valid_window_id(id) {
                return Err(io::Error::other("Invalid saved window identity"));
            }
            let root = base.join("windows").join(id);
            if !fs::symlink_metadata(&root)?.file_type().is_dir() {
                return Err(io::Error::other("Invalid saved window directory"));
            }
            private_directory(&root)?;
            root
        }
    };
    let ownership = lock(&root)?;
    Ok(WindowClaim { root, ownership })
}

fn window_ids(base: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(base.join("windows")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !valid_window_id(&id) || !entry.file_type()?.is_dir() {
            continue;
        }
        if ids.len() == MAX_WINDOWS {
            return Err(io::Error::other("Saved window limit reached"));
        }
        ids.push(id);
    }
    ids.sort();
    Ok(ids)
}

/// Only the primary claimant enumerates secondary windows. Live windows are
/// skipped; the child must still claim its own lock before touching recovery.
pub fn restorable_windows(primary: &WindowClaim) -> io::Result<Vec<String>> {
    let mut ids = Vec::new();
    for id in window_ids(primary.root())? {
        match lock(&primary.root.join("windows").join(&id)) {
            Ok(ownership) => {
                drop(ownership);
                ids.push(id);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(ids)
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn private_directory_rejects_symlink_and_tightens_owned_dir() {
        let root = std::env::temp_dir().join(format!("kwil-ws-priv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let target = root.join("real");
        fs::create_dir(&target).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(private_directory(&link).is_err());

        let loose = root.join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();
        private_directory(&loose).unwrap();
        assert_eq!(fs::symlink_metadata(&loose).unwrap().mode() & 0o077, 0);

        let lock_file = lock(&loose).unwrap();
        drop(lock_file);
        assert_eq!(fs::symlink_metadata(loose.join("workspace.lock")).unwrap().mode() & 0o077, 0);

        let _ = fs::remove_dir_all(&root);
    }
}
