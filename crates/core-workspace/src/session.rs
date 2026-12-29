//! Bounded metadata only. No document contents or snapshots are retained here.
//! All filesystem entry points are worker-only; `SessionWorker::spawn` does no disk I/O.
use std::{
    collections::VecDeque,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread::{self, JoinHandle},
};

pub const MAX_TABS: usize = 128;
pub const MAX_RECENT: usize = 64;
pub const MAX_CLOSED: usize = 64;
/// Expanded folders remembered for the open folder.
pub const MAX_FOLDERS: usize = 64;
pub const MAX_PATH_BYTES: usize = 32 * 1024;
const MAX_METADATA: usize = 9 * 1024 * 1024;

/// Allocated monotonically within a session, persisted across restarts. Never reuse an ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct DocumentId(pub u64);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tab {
    pub id: DocumentId,
    pub path: Option<PathBuf>,
    /// Last named destination for an unverified recovered buffer. Context only:
    /// never a writable backing, open-path identity or destination reservation.
    /// Mutually exclusive with `path`, keeping per-tab path storage bounded.
    pub recovery_path: Option<PathBuf>,
    pub revision: u64,
    pub saved_revision: u64,
    /// Byte offsets in the original encoding, including BOM.
    pub cursor: u64,
    pub anchor: u64,
    pub first_visible_line: u64,
    /// Requested horizontal byte origin; frontends align each visible row independently.
    pub first_byte_column: u64,
}

/// The folder shown beside the text and the folders open inside it.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct OpenFolder {
    pub root: PathBuf,
    pub expanded: Vec<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Session {
    next_id: u64,
    tabs: Vec<Tab>,
    active: Option<DocumentId>,
    recent: VecDeque<PathBuf>,
    closed: VecDeque<Tab>,
    folder: Option<OpenFolder>,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            next_id: 1,
            tabs: Vec::new(),
            active: None,
            recent: VecDeque::new(),
            closed: VecDeque::new(),
            folder: None,
        }
    }
}
impl Session {
    pub fn folder(&self) -> Option<&OpenFolder> {
        self.folder.as_ref()
    }
    pub fn set_folder(&mut self, mut folder: Option<OpenFolder>) -> io::Result<()> {
        if let Some(folder) = &mut folder {
            folder.expanded.truncate(MAX_FOLDERS);
        }
        validate_folder(folder.as_ref())?;
        self.folder = folder;
        Ok(())
    }
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn active(&self) -> Option<DocumentId> {
        self.active
    }
    pub fn recent(&self) -> &VecDeque<PathBuf> {
        &self.recent
    }
    pub fn closed(&self) -> &VecDeque<Tab> {
        &self.closed
    }
    pub fn tab_mut(&mut self, id: DocumentId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    /// Updates Save As metadata and recents without changing document identity.
    pub fn set_path(&mut self, id: DocumentId, path: PathBuf) -> io::Result<()> {
        validate_path(&path)?;
        if !path.is_absolute() || self.tabs.iter().any(|t| t.id != id && t.path.as_ref() == Some(&path)) {
            return Err(invalid("relative or duplicate tab path"));
        }
        let tab = self.tab_mut(id).ok_or_else(|| invalid("unknown document ID"))?;
        tab.path = Some(path.clone());
        tab.recovery_path = None;
        self.touch_recent(path);
        Ok(())
    }
    pub fn activate(&mut self, id: DocumentId) -> bool {
        if self.tabs.iter().any(|t| t.id == id) {
            self.active = Some(id);
            true
        } else {
            false
        }
    }
    /// Moves a tab to `index` of the strip, clamped to its end. The order of
    /// `tabs` is the order on screen and is stored with the session.
    pub fn move_tab(&mut self, id: DocumentId, index: usize) -> bool {
        let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else { return false };
        let to = index.min(self.tabs.len() - 1);
        if from == to {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        true
    }
    pub fn open(&mut self, path: Option<PathBuf>) -> io::Result<DocumentId> {
        if let Some(path) = &path {
            validate_path(path)?;
            if !path.is_absolute() {
                return Err(invalid("session paths must be absolute"));
            }
            if let Some(id) = self.tabs.iter().find(|t| t.path.as_ref() == Some(path)).map(|t| t.id) {
                self.touch_recent(path.clone());
                self.active = Some(id);
                return Ok(id);
            }
        }
        if self.tabs.len() == MAX_TABS {
            return Err(invalid("tab limit reached"));
        }
        let id = DocumentId(self.next_id);
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| invalid("document ID exhausted"))?;
        if let Some(path) = &path {
            self.touch_recent(path.clone());
        }
        self.tabs.push(Tab {
            id,
            path,
            recovery_path: None,
            revision: 0,
            saved_revision: 0,
            cursor: 0,
            anchor: 0,
            first_visible_line: 0,
            first_byte_column: 0,
        });
        self.active = Some(id);
        Ok(id)
    }
    /// Restores a journal whose metadata write was interrupted. Keeps its ID and
    /// advances the allocator; never silently substitutes a new document ID.
    pub fn restore_tab(&mut self, tab: Tab) -> io::Result<()> {
        if self.tabs.len() >= MAX_TABS
            || tab.id.0 == 0
            || self.tabs.iter().chain(self.closed.iter()).any(|t| t.id == tab.id)
        {
            return Err(invalid("restored tab limit/identity"));
        }
        if let Some(path) = &tab.path {
            validate_path(path)?;
            if !path.is_absolute() || self.tabs.iter().any(|t| t.path.as_ref() == Some(path)) {
                return Err(invalid("restored tab path"));
            }
        }
        validate_recovery_path(&tab)?;
        let next = tab.id.0.checked_add(1).ok_or_else(|| invalid("document ID exhausted"))?;
        self.next_id = self.next_id.max(next);
        self.active = Some(tab.id);
        if let Some(path) = &tab.path {
            self.touch_recent(path.clone());
        }
        self.tabs.push(tab);
        Ok(())
    }
    pub fn close(&mut self, id: DocumentId) -> bool {
        // A bounded history must not silently evict unrecoverable unsaved work.
        // The frontend can reopen/save or explicitly discard that entry first.
        if self.closed.len() == MAX_CLOSED && self.closed.back().is_some_and(|t| t.revision != t.saved_revision) {
            return false;
        }
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        let tab = self.tabs.remove(index);
        self.closed.push_front(tab);
        self.closed.truncate(MAX_CLOSED);
        if self.active == Some(id) {
            self.active = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))).map(|t| t.id);
        }
        true
    }
    /// Call only after the model/user explicitly discarded this closed document.
    /// This changes metadata only; journal retention/deletion remains caller-owned.
    pub fn discard_closed(&mut self, id: DocumentId) -> bool {
        let Some(i) = self.closed.iter().position(|t| t.id == id) else {
            return false;
        };
        self.closed.remove(i);
        true
    }
    /// Remove a never-accepted, clean open placeholder after its worker has
    /// acknowledged cancellation. The caller owns that admission proof and
    /// source retirement; this must not replace ordinary document close.
    /// Closed history, recent paths and monotonically allocated IDs stay intact.
    pub fn cancel_open(&mut self, id: DocumentId) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else { return false };
        if self.tabs[index].revision != self.tabs[index].saved_revision {
            return false;
        }
        self.tabs.remove(index);
        if self.active == Some(id) {
            self.active = self.tabs.get(index.min(self.tabs.len().saturating_sub(1))).map(|tab| tab.id);
        }
        true
    }
    /// Reuses the stable ID and journal. Closing must not delete that journal.
    pub fn reopen_closed(&mut self) -> io::Result<Option<DocumentId>> {
        if self.tabs.len() == MAX_TABS {
            return Err(invalid("tab limit reached"));
        }
        let Some(tab) = self.closed.pop_front() else {
            return Ok(None);
        };
        if self.tabs.iter().any(|t| t.path.is_some() && t.path == tab.path) {
            self.closed.push_front(tab);
            return Err(invalid("path is already open"));
        }
        let id = tab.id;
        if let Some(path) = &tab.path {
            self.touch_recent(path.clone());
        }
        self.tabs.push(tab);
        self.active = Some(id);
        Ok(Some(id))
    }
    fn touch_recent(&mut self, path: PathBuf) {
        self.recent.retain(|p| p != &path);
        self.recent.push_front(path);
        self.recent.truncate(MAX_RECENT);
    }
    pub fn validate(&self) -> io::Result<()> {
        if self.next_id == 0 {
            return Err(invalid("zero next document ID"));
        }
        if self.tabs.len() > MAX_TABS || self.closed.len() > MAX_CLOSED || self.recent.len() > MAX_RECENT {
            return Err(invalid("session limit"));
        }
        let mut ids = std::collections::HashSet::new();
        let mut paths = std::collections::HashSet::new();
        for tab in self.tabs.iter().chain(self.closed.iter()) {
            if tab.id.0 == 0 || tab.id.0 >= self.next_id || !ids.insert(tab.id) {
                return Err(invalid("invalid document ID"));
            }
            if let Some(path) = &tab.path {
                validate_path(path)?;
                if !path.is_absolute() {
                    return Err(invalid("relative session path"));
                }
            }
            validate_recovery_path(tab)?;
        }
        for tab in &self.tabs {
            if let Some(path) = &tab.path
                && !paths.insert(path)
            {
                return Err(invalid("duplicate tab path"));
            }
        }
        for path in &self.recent {
            validate_path(path)?;
            if !path.is_absolute() {
                return Err(invalid("relative recent path"));
            }
        }
        if self.active.is_some_and(|id| !self.tabs.iter().any(|t| t.id == id)) {
            return Err(invalid("invalid active tab"));
        }
        validate_folder(self.folder.as_ref())
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        let mut b = Vec::new();
        b.extend_from_slice(b"KWS3");
        put64(&mut b, self.next_id);
        put64(&mut b, self.active.map_or(0, |id| id.0));
        let closed: Vec<_> = self.closed.iter().collect();
        for group in [self.tabs.iter().collect::<Vec<_>>(), closed] {
            put32(&mut b, group.len() as u32);
            for t in group {
                put64(&mut b, t.id.0);
                for v in [t.revision, t.saved_revision, t.cursor, t.anchor, t.first_visible_line, t.first_byte_column] {
                    put64(&mut b, v);
                }
                put_path(&mut b, t.path.as_deref())?;
                put_path(&mut b, t.recovery_path.as_deref())?;
            }
        }
        put32(&mut b, self.recent.len() as u32);
        for p in &self.recent {
            put_path(&mut b, Some(p))?;
        }
        let checksum = checksum(&b);
        put32(&mut b, checksum);
        Ok(b)
    }
    fn decode(b: &[u8]) -> io::Result<Self> {
        if b.len() < 8 || b.len() > MAX_METADATA {
            return Err(invalid("metadata size"));
        }
        let (body, tail) = b.split_at(b.len() - 4);
        if checksum(body) != u32::from_le_bytes(tail.try_into().unwrap()) {
            return Err(invalid("metadata checksum"));
        }
        let mut r = Decoder::new(body);
        let (horizontal, recovery_context) = match r.take(4)? {
            b"KWS1" => (false, false),
            b"KWS2" => (true, false),
            b"KWS3" => (true, true),
            _ => return Err(invalid("metadata version")),
        };
        let next_id = r.u64()?;
        let active = match r.u64()? {
            0 => None,
            id => Some(DocumentId(id)),
        };
        let mut groups = Vec::new();
        for cap in [MAX_TABS, MAX_CLOSED] {
            let n = r.count(cap)?;
            let mut group = Vec::with_capacity(n);
            for _ in 0..n {
                group.push(Tab {
                    id: DocumentId(r.u64()?),
                    revision: r.u64()?,
                    saved_revision: r.u64()?,
                    cursor: r.u64()?,
                    anchor: r.u64()?,
                    first_visible_line: r.u64()?,
                    first_byte_column: if horizontal { r.u64()? } else { 0 },
                    path: r.path()?,
                    recovery_path: if recovery_context { r.path()? } else { None },
                });
            }
            groups.push(group);
        }
        let n = r.count(MAX_RECENT)?;
        let mut recent = VecDeque::new();
        for _ in 0..n {
            recent.push_back(r.path()?.ok_or_else(|| invalid("missing recent path"))?);
        }
        r.end()?;
        let closed = groups.pop().unwrap().into();
        let tabs = groups.pop().unwrap();
        let session = Self { next_id, active, tabs, closed, recent, folder: None };
        session.validate()?;
        Ok(session)
    }
}

/// The open folder has a file of its own next to the session: beta 12 and older
/// refuse a session with more in it, and would lose the tabs.
impl OpenFolder {
    fn file(session: &Path) -> PathBuf {
        session.with_extension("folder")
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut b = b"KWF1".to_vec();
        put_path(&mut b, Some(&self.root))?;
        put32(&mut b, self.expanded.len() as u32);
        for path in &self.expanded {
            put_path(&mut b, Some(path))?;
        }
        let checksum = checksum(&b);
        put32(&mut b, checksum);
        Ok(b)
    }
    fn decode(b: &[u8]) -> io::Result<Self> {
        let (body, tail) = b.split_at_checked(b.len().saturating_sub(4)).ok_or_else(|| invalid("folder size"))?;
        if tail != checksum(body).to_le_bytes() {
            return Err(invalid("folder checksum"));
        }
        let mut r = Decoder::new(body);
        if r.take(4)? != b"KWF1" {
            return Err(invalid("folder version"));
        }
        let root = r.path()?.ok_or_else(|| invalid("missing folder path"))?;
        let expanded = (0..r.count(MAX_FOLDERS)?)
            .map(|_| r.path()?.ok_or_else(|| invalid("missing folder path")))
            .collect::<io::Result<_>>()?;
        r.end()?;
        let folder = Self { root, expanded };
        validate_folder(Some(&folder))?;
        Ok(folder)
    }
    /// A folder that cannot be read back is only closed; the tabs are not lost.
    fn load(session: &Path) -> Option<Self> {
        let mut b = Vec::new();
        File::open(Self::file(session)).ok()?.take(MAX_METADATA as u64).read_to_end(&mut b).ok()?;
        Self::decode(&b).ok()
    }
    /// Written only when it changed: sessions are saved far more often.
    fn store(folder: Option<&Self>, session: &Path) -> io::Result<()> {
        if folder == Self::load(session).as_ref() {
            return Ok(());
        }
        let path = Self::file(session);
        match folder {
            Some(folder) => replace_private(&path, &folder.encode()?),
            None => match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
        }
    }
}

fn validate_folder(folder: Option<&OpenFolder>) -> io::Result<()> {
    let Some(folder) = folder else { return Ok(()) };
    if folder.expanded.len() > MAX_FOLDERS {
        return Err(invalid("open folder limit"));
    }
    for path in std::iter::once(&folder.root).chain(&folder.expanded) {
        validate_path(path)?;
        if !path.is_absolute() {
            return Err(invalid("relative folder path"));
        }
    }
    Ok(())
}

fn validate_recovery_path(tab: &Tab) -> io::Result<()> {
    if let Some(path) = &tab.recovery_path {
        validate_path(path)?;
        if !path.is_absolute() || tab.path.is_some() {
            return Err(invalid("recovery context requires an absolute path without a named backing"));
        }
    }
    Ok(())
}

/// Worker-only load. Missing means a new session; corruption is never silently reset.
pub fn load_session(path: &Path) -> io::Result<Session> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Session::default()),
        Err(e) => return Err(e),
    };
    if f.metadata()?.len() > MAX_METADATA as u64 {
        return Err(invalid("metadata size"));
    }
    let mut b = Vec::new();
    (&mut f).take(MAX_METADATA as u64 + 1).read_to_end(&mut b)?;
    let mut session = Session::decode(&b)?;
    session.folder = OpenFolder::load(path);
    Ok(session)
}

/// Worker-only atomic replacement, serialized across workers/processes by an OS lock.
pub fn store_session(path: &Path, session: &Session) -> io::Result<()> {
    let bytes = session.encode()?;
    let mut lock_options = OpenOptions::new();
    lock_options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options.mode(0o600);
    }
    let lock = lock_options.open(path.with_extension("session-lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    replace_private(path, &bytes)?;
    OpenFolder::store(session.folder.as_ref(), path)
}
/// Under the session lock: write a private file next to `path`, then rename it.
fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| invalid("metadata parent"))?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".kwil-session-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    // Never clean up a preexisting name if create_new refused it.
    let mut f = private_new(&temp)?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        atomic_replace(&temp, path)?;
        sync_parent(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
type SessionWrite = (Session, SyncSender<io::Result<()>>);
pub struct SessionWorker {
    tx: Option<SyncSender<SessionWrite>>,
    pub loaded: Receiver<io::Result<Session>>,
    join: Option<JoinHandle<()>>,
}
impl SessionWorker {
    pub fn spawn(path: PathBuf) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<SessionWrite>(2);
        let (events_tx, loaded) = mpsc::sync_channel(1);
        let join = thread::Builder::new().name("kwil-session".into()).spawn(move || {
            let _ = events_tx.try_send(load_session(&path));
            while let Ok((s, reply)) = rx.recv() {
                let _ = reply.try_send(store_session(&path, &s));
            }
        })?;
        Ok(Self { tx: Some(tx), loaded, join: Some(join) })
    }
    /// A refused session goes back to the caller whole, for the next attempt.
    #[allow(clippy::result_large_err)]
    pub fn try_save(&self, session: Session) -> Result<Receiver<io::Result<()>>, TrySendError<Session>> {
        let (reply, result) = mpsc::sync_channel(1);
        if let Err(error) = session.validate() {
            let _ = reply.try_send(Err(error));
            return Ok(result);
        }
        self.tx.as_ref().unwrap().try_send((session, reply)).map(|_| result).map_err(|e| match e {
            TrySendError::Full((s, _)) => TrySendError::Full(s),
            TrySendError::Disconnected((s, _)) => TrySendError::Disconnected(s),
        })
    }
    /// Worker/shutdown thread only: drains queued writes and joins. Never call from UI input.
    pub fn shutdown(mut self) -> io::Result<()> {
        self.tx.take();
        self.join.take().unwrap().join().map_err(|_| io::Error::other("session worker panicked"))
    }
}
impl Drop for SessionWorker {
    fn drop(&mut self) {
        self.tx.take(); /* detached worker drains; explicit shutdown joins */
    }
}

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
pub(crate) fn put32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn put64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn validate_path(p: &Path) -> io::Result<()> {
    if p.as_os_str().len() > MAX_PATH_BYTES {
        return Err(invalid("path size"));
    }
    let bytes = path_bytes(p);
    #[cfg(unix)]
    let nul = bytes.contains(&0);
    #[cfg(windows)]
    let nul = bytes.as_chunks::<2>().0.contains(&[0, 0]);
    if bytes.is_empty() || bytes.len() > MAX_PATH_BYTES || nul {
        return Err(invalid("path size or NUL"));
    }
    Ok(())
}
#[cfg(unix)]
fn path_bytes(p: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().to_vec()
}
#[cfg(windows)]
fn path_bytes(p: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect()
}
pub(crate) fn put_path(b: &mut Vec<u8>, p: Option<&Path>) -> io::Result<()> {
    if let Some(p) = p {
        validate_path(p)?;
        let bytes = path_bytes(p);
        put32(b, bytes.len() as u32);
        b.extend(bytes);
    } else {
        put32(b, 0);
    }
    Ok(())
}
pub(crate) struct Decoder<'a> {
    b: &'a [u8],
    pos: usize,
}
impl<'a> Decoder<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }
    pub(crate) fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| invalid("length overflow"))?;
        let b = self.b.get(self.pos..end).ok_or_else(|| invalid("truncated record"))?;
        self.pos = end;
        Ok(b)
    }
    pub(crate) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub(crate) fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub(crate) fn count(&mut self, cap: usize) -> io::Result<usize> {
        let n = self.u32()? as usize;
        if n > cap {
            return Err(invalid("count limit"));
        }
        Ok(n)
    }
    pub(crate) fn path(&mut self) -> io::Result<Option<PathBuf>> {
        let n = self.count(MAX_PATH_BYTES)?;
        if n == 0 {
            return Ok(None);
        }
        let b = self.take(n)?;
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            if b.contains(&0) {
                return Err(invalid("NUL path"));
            }
            PathBuf::from(OsString::from_vec(b.to_vec()))
        };
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            if n % 2 != 0 {
                return Err(invalid("UTF-16 path size"));
            }
            let wide: Vec<u16> = b.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            if wide.contains(&0) {
                return Err(invalid("NUL path"));
            }
            PathBuf::from(OsString::from_wide(&wide))
        };
        Ok(Some(path))
    }
    pub(crate) fn end(&self) -> io::Result<()> {
        if self.pos == self.b.len() { Ok(()) } else { Err(invalid("trailing bytes")) }
    }
}
pub(crate) fn checksum(b: &[u8]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut entries = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = (crc >> 1) ^ (0xedb88320u32 & (0u32.wrapping_sub(crc & 1)));
                bit += 1;
            }
            entries[i] = crc;
            i += 1;
        }
        entries
    }
    const TABLE: [u32; 256] = table();
    let mut crc = !0u32;
    for &v in b {
        crc = (crc >> 8) ^ TABLE[((crc as u8) ^ v) as usize];
    }
    !crc
}
pub(crate) fn private_new(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).read(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}
pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()?;
    }
    let _ = path;
    Ok(())
}
pub(crate) fn atomic_replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::rename(from, to)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod cancelled_open_tests {
    use super::*;

    #[test]
    fn cancel_open_preserves_full_history_and_never_reuses_identity() {
        let mut session = Session::default();
        for _ in 0..MAX_CLOSED {
            let id = session.open(None).unwrap();
            assert!(session.close(id));
        }
        session.closed.back_mut().unwrap().revision = 1; // unrecoverable oldest entry must remain
        let history = session.closed.clone();
        let remaining = session.open(None).unwrap();
        let cancelled = session.open(None).unwrap();
        let recent = session.recent.clone();
        let next = session.next_id;
        assert!(session.cancel_open(cancelled));
        assert_eq!(session.active(), Some(remaining));
        assert_eq!(session.closed, history);
        assert_eq!(session.recent, recent);
        assert_eq!(session.next_id, next);
        assert!(!session.cancel_open(cancelled));
        assert_eq!(session.open(None).unwrap().0, next);
        session.tab_mut(remaining).unwrap().revision = 1;
        assert!(!session.cancel_open(remaining), "dirty metadata cannot be cancelled as an unopened placeholder");
        assert!(session.tabs().iter().any(|tab| tab.id == remaining));
    }
}

#[cfg(test)]
mod tab_order_tests {
    use super::*;

    fn order(session: &Session) -> Vec<u64> {
        session.tabs().iter().map(|tab| tab.id.0).collect()
    }

    #[test]
    fn move_tab_keeps_every_tab_the_active_one_and_the_history() {
        let mut session = Session::default();
        let ids: Vec<_> = (0..4).map(|_| session.open(None).unwrap()).collect();
        let closed = session.open(None).unwrap();
        assert!(session.close(closed));
        session.activate(ids[1]);
        assert!(session.move_tab(ids[0], 2));
        assert_eq!(order(&session), [2, 3, 1, 4]);
        assert!(session.move_tab(ids[3], 0));
        assert_eq!(order(&session), [4, 2, 3, 1]);
        assert!(session.move_tab(ids[3], usize::MAX), "past the end means last");
        assert_eq!(order(&session), [2, 3, 1, 4]);
        assert!(!session.move_tab(ids[3], 3), "already there");
        assert!(!session.move_tab(closed, 0), "closed tabs have no place in the strip");
        assert_eq!(session.active(), Some(ids[1]));
        assert_eq!(session.closed().len(), 1);
        session.validate().unwrap();
        assert!(!Session::default().move_tab(ids[0], 0));
    }

    #[test]
    fn tab_order_survives_a_stored_session() {
        let root = std::env::temp_dir().join(format!("kwil-tab-order-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("session");
        let mut session = Session::default();
        let ids: Vec<_> = (0..3).map(|_| session.open(None).unwrap()).collect();
        session.move_tab(ids[2], 0);
        store_session(&path, &session).unwrap();
        let loaded = load_session(&path).unwrap();
        assert_eq!(order(&loaded), [3, 1, 2]);
        assert_eq!(loaded, session);
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod horizontal_codec_tests {
    use super::*;

    #[test]
    fn horizontal_origin_round_trips_for_open_and_closed_tabs() {
        let mut session = Session::default();
        let first = session.open(None).unwrap();
        session.tab_mut(first).unwrap().first_byte_column = 123_456;
        assert!(session.close(first));
        let second = session.open(None).unwrap();
        session.tab_mut(second).unwrap().first_byte_column = u64::MAX;
        let bytes = session.encode().unwrap();
        assert_eq!(&bytes[..4], b"KWS3");
        let decoded = Session::decode(&bytes).unwrap();
        assert_eq!(decoded, session);
        assert_eq!(decoded.closed()[0].first_byte_column, 123_456);
        assert_eq!(decoded.tabs()[0].first_byte_column, u64::MAX);
    }

    #[test]
    fn prior_named_metadata_versions_migrate_without_granting_recovery_context_a_backing() {
        for horizontal in [false, true] {
            let name = std::env::temp_dir().join("kwil-legacy-native-name.txt");
            let mut bytes = if horizontal { b"KWS2".to_vec() } else { b"KWS1".to_vec() };
            put64(&mut bytes, 2);
            put64(&mut bytes, 1);
            put32(&mut bytes, 1);
            for value in [1, 9, 8, 6, 5, 4] {
                put64(&mut bytes, value);
            }
            if horizontal {
                put64(&mut bytes, 23);
            }
            put_path(&mut bytes, Some(&name)).unwrap();
            put32(&mut bytes, 0);
            put32(&mut bytes, 0);
            let crc = checksum(&bytes);
            put32(&mut bytes, crc);
            let migrated = Session::decode(&bytes).unwrap();
            let tab = &migrated.tabs()[0];
            assert_eq!(tab.path.as_ref(), Some(&name));
            assert!(tab.recovery_path.is_none());
            assert_eq!(
                (tab.revision, tab.saved_revision, tab.cursor, tab.anchor, tab.first_visible_line),
                (9, 8, 6, 5, 4)
            );
            assert_eq!(tab.first_byte_column, if horizontal { 23 } else { 0 });
            let current = migrated.encode().unwrap();
            assert_eq!(&current[..4], b"KWS3");
            assert_eq!(Session::decode(&current).unwrap(), migrated);
        }
    }

    #[test]
    fn open_folder_has_its_own_file_and_the_session_stays_readable_for_beta_12() {
        let dir = std::env::temp_dir().join(format!("kwil-open-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("session.kws");
        let root = std::env::temp_dir().join("project-日本");
        let mut session = Session::default();
        session.open(Some(root.join("a.txt"))).unwrap();
        store_session(&path, &session).unwrap();
        let without = fs::read(&path).unwrap();
        let folder = OpenFolder { root: root.clone(), expanded: vec![root.join("src"), root.join("src/deep")] };
        session.set_folder(Some(folder.clone())).unwrap();
        store_session(&path, &session).unwrap();
        // Beta 12 accepts versions 1 to 3 and no trailing bytes.
        assert_eq!(fs::read(&path).unwrap(), without, "an open folder does not change the session file");
        assert_eq!(&without[..4], b"KWS3");
        assert_eq!(load_session(&path).unwrap(), session);
        // Damage costs the folder, never the tabs.
        fs::write(dir.join("session.folder"), b"KWF1 broken").unwrap();
        let loaded = load_session(&path).unwrap();
        assert_eq!((loaded.tabs(), loaded.folder()), (session.tabs(), None));
        store_session(&path, &session).unwrap();
        assert_eq!(load_session(&path).unwrap().folder(), Some(&folder), "and the next save repairs it");
        assert!(session.set_folder(Some(OpenFolder { root: "relative".into(), expanded: vec![] })).is_err());
        assert_eq!(session.folder(), Some(&folder), "a refused folder changes nothing");
        let many = (0..MAX_FOLDERS + 9).map(|n| root.join(n.to_string())).collect();
        session.set_folder(Some(OpenFolder { root, expanded: many })).unwrap();
        assert_eq!(session.folder().unwrap().expanded.len(), MAX_FOLDERS);
        session.set_folder(None).unwrap();
        store_session(&path, &session).unwrap();
        assert_eq!(load_session(&path).unwrap().folder(), None);
        assert!(!dir.join("session.folder").exists(), "a closed folder leaves nothing behind");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prior_metadata_decodes_with_zero_horizontal_origin_and_migrates() {
        // Exact v1 layout, independent of the new encoder. One untitled open tab.
        let mut bytes = b"KWS1".to_vec();
        put64(&mut bytes, 2); // next ID
        put64(&mut bytes, 1); // active ID
        put32(&mut bytes, 1); // tabs
        for value in [1, 7, 7, 3, 3, 15] {
            put64(&mut bytes, value);
        }
        put_path(&mut bytes, None).unwrap();
        put32(&mut bytes, 0); // closed
        put32(&mut bytes, 0); // recents
        let crc = checksum(&bytes);
        put32(&mut bytes, crc);
        let session = Session::decode(&bytes).unwrap();
        let tab = &session.tabs()[0];
        assert_eq!(tab.id, DocumentId(1));
        assert_eq!((tab.revision, tab.cursor, tab.first_visible_line), (7, 3, 15));
        assert_eq!(tab.first_byte_column, 0);
        assert_eq!(Session::decode(&session.encode().unwrap()).unwrap(), session);
    }
}
