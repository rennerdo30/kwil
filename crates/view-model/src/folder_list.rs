//! The open folder as a plain list: folders first, then files, one level read
//! at a time. All directory reads run on a few worker threads that start with
//! the first opened folder; this model only keeps bounded names and metadata.
//!
//! There is no polling and no recursive watch. A level is read again when it is
//! expanded, when the list appears or the window gets the focus back, and when
//! Kwil itself saved a file into it. Nothing is read while the list is hidden.
use crate::palette_session::display_text;
use kwil_core_workspace::catalogue::{Cancellation, Entry, Listing, list};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};

/// Entries one level shows before "Show more", and what each click adds.
pub const PAGE: usize = 500;
/// Folders shown open at a time, in the list and in the saved session.
pub const MAX_OPEN: usize = kwil_core_workspace::session::MAX_FOLDERS;
/// Levels kept in memory, so that a folder opens again with what was in it.
const MAX_LEVELS: usize = 4 * MAX_OPEN;
/// Reads that run side by side: a folder that does not answer, on a sleeping
/// drive or a lost server, does not hold up the others.
const READERS: usize = 4;

const GONE: &str = "Folder is gone";
const NO_ACCESS: &str = "No access";
const NOT_REACHABLE: &str = "Drive not reachable";
const NOT_READABLE: &str = "Cannot be read";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Folder {
        open: bool,
    },
    /// A symbolic link or a junction to a folder. It never opens in the list,
    /// so a link to a folder above cannot lead round in circles.
    LinkedFolder,
    File,
    /// More entries exist in `path` than the list shows.
    More,
    /// The level is being read, is empty or could not be read.
    Note(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Native path; `name` is display text only.
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub kind: RowKind,
    /// Row of the folder this one is in; `None` at the top level.
    pub parent: Option<usize>,
    /// Place among the rows of the same level, from 0, and their number.
    pub position: usize,
    pub siblings: usize,
}

/// What the window has to do after a row was activated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Open(PathBuf),
    /// Nothing happened, and this is why.
    Say(String),
}

struct Level {
    open: bool,
    limit: usize,
    listing: Option<Result<Listing, &'static str>>,
    reading: Option<Reading>,
}
/// The one read of a level that runs now. However often another one is asked
/// for meanwhile, a single one follows.
struct Reading {
    id: u64,
    /// Then read the open folders inside as well.
    inside: bool,
    again: Option<bool>,
}

struct Request {
    path: PathBuf,
    limit: usize,
    id: u64,
}
type Answer = (PathBuf, u64, Result<Listing, &'static str>);
/// Reads one level: `catalogue::list`, or what a test puts in its place.
type Source = fn(&Path, usize, &Cancellation) -> io::Result<Listing>;

struct Workers {
    source: Source,
    wake: Arc<dyn Fn() + Send + Sync>,
    requests: mpsc::Sender<Request>,
    incoming: Arc<Mutex<mpsc::Receiver<Request>>>,
    outgoing: mpsc::Sender<Answer>,
    answers: mpsc::Receiver<Answer>,
    cancel: Cancellation,
    threads: usize,
    running: usize,
}
impl Workers {
    fn start(source: Source, wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        let (requests, incoming) = mpsc::channel();
        let (outgoing, answers) = mpsc::channel();
        let incoming = Arc::new(Mutex::new(incoming));
        let cancel = Cancellation::default();
        let mut workers = Self { source, wake, requests, incoming, outgoing, answers, cancel, threads: 0, running: 0 };
        workers.spawn()?;
        Ok(workers)
    }
    fn spawn(&mut self) -> io::Result<()> {
        let (incoming, outgoing) = (self.incoming.clone(), self.outgoing.clone());
        let (source, stop, wake) = (self.source, self.cancel.clone(), self.wake.clone());
        std::thread::Builder::new().name("kwil-folder-list".into()).spawn(move || {
            loop {
                // The lock is free again before the read starts.
                let request = incoming.lock().unwrap().recv();
                let Ok(request) = request else { return };
                if stop.is_cancelled() {
                    return;
                }
                let result = source(&request.path, request.limit, &stop);
                let result = result.map_err(|error| problem(&request.path, &error));
                if outgoing.send((request.path, request.id, result)).is_err() {
                    return;
                }
                wake();
            }
        })?;
        self.threads += 1;
        Ok(())
    }
    fn send(&mut self, request: Request) {
        if self.running >= self.threads && self.threads < READERS {
            // Without another thread the request only waits for its turn.
            let _ = self.spawn();
        }
        self.running += 1;
        let _ = self.requests.send(request);
    }
    fn answers(&mut self) -> Vec<Answer> {
        let answers: Vec<_> = self.answers.try_iter().collect();
        self.running -= answers.len();
        answers
    }
}
impl Drop for Workers {
    /// Ends the threads after their current read. Never joins: a slow network
    /// folder must not block the input thread.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Why a level could not be read, in words that fit the narrow list. Runs on a
/// worker: without its drive or server a folder is not reachable, not gone.
fn problem(folder: &Path, error: &io::Error) -> &'static str {
    /// Not ready, no network path or name, connection lost, device removed.
    #[cfg(windows)]
    const DRIVE_ERRORS: [i32; 9] = [15, 21, 51, 53, 59, 64, 67, 1167, 1231];
    #[cfg(windows)]
    if error.raw_os_error().is_some_and(|code| DRIVE_ERRORS.contains(&code)) {
        return NOT_REACHABLE;
    }
    use io::ErrorKind as Kind;
    match error.kind() {
        Kind::PermissionDenied => NO_ACCESS,
        Kind::NotFound if folder.ancestors().last().is_some_and(Path::exists) => GONE,
        Kind::NotFound
        | Kind::HostUnreachable
        | Kind::NetworkUnreachable
        | Kind::NetworkDown
        | Kind::NotConnected
        | Kind::TimedOut => NOT_REACHABLE,
        _ => NOT_READABLE,
    }
}

pub struct FolderList {
    source: Source,
    wake: Arc<dyn Fn() + Send + Sync>,
    workers: Option<Workers>,
    root: Option<PathBuf>,
    levels: BTreeMap<PathBuf, Level>,
    rows: Vec<Row>,
    selected: usize,
    shown: bool,
    next: u64,
}

impl FolderList {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            source: list,
            wake: Arc::new(wake),
            workers: None,
            root: None,
            levels: BTreeMap::new(),
            rows: Vec::new(),
            selected: 0,
            shown: true,
            next: 0,
        }
    }
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
    /// The name shown above the list; a drive root has no last component.
    pub fn title(&self) -> String {
        let Some(root) = &self.root else { return String::new() };
        display_text(&root.file_name().unwrap_or(root.as_os_str()).to_string_lossy())
    }
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    /// Open folders below the root, for the saved session. A folder counts while
    /// the ones above it are open, also when they could not be read just now.
    pub fn expanded(&self) -> Vec<PathBuf> {
        let root = self.root.as_deref();
        let open = |path: &Path| self.levels.get(path).is_some_and(|level| level.open);
        let below = self.levels.keys().filter(|path| Some(path.as_path()) != root);
        let shown = below.filter(|path| path.ancestors().take_while(|path| Some(*path) != root).all(open));
        shown.take(MAX_OPEN).cloned().collect()
    }
    /// Show another folder. `expanded` restores folders that were open.
    pub fn open(&mut self, root: PathBuf, expanded: &[PathBuf]) -> io::Result<()> {
        if self.root.as_ref() == Some(&root) {
            self.refresh();
            return Ok(());
        }
        // New threads, because the old ones may still wait for the last folder.
        self.workers = Some(Workers::start(self.source, self.wake.clone())?);
        let restored = expanded.iter().filter(|path| path.starts_with(&root)).take(MAX_OPEN);
        self.levels = restored.chain([&root]).map(|path| (path.clone(), Level::new())).collect();
        self.selected = 0;
        self.rows.clear();
        self.root = Some(root);
        self.refresh();
        self.rebuild(None);
        Ok(())
    }
    pub fn close(&mut self) {
        self.workers = None;
        self.root = None;
        self.levels.clear();
        self.rows.clear();
        self.selected = 0;
    }
    /// Whether the list is on the screen. When it appears it is read again.
    pub fn set_shown(&mut self, shown: bool) {
        if !std::mem::replace(&mut self.shown, shown) && shown {
            self.refresh();
        }
    }
    /// Take finished reads after a worker wake. True when the list changed.
    pub fn worker_ready(&mut self) -> bool {
        let Some(workers) = &mut self.workers else { return false };
        let (mut changed, mut arrived) = (false, None);
        for (path, id, result) in workers.answers() {
            let Some(level) = self.levels.get_mut(&path) else { continue };
            let Some(reading) = level.reading.take_if(|reading| reading.id == id) else { continue };
            if level.listing.as_ref() != Some(&result) {
                changed = true;
                arrived = self.arrived(&path, &result).or(arrived);
                self.forget_missing(&path, &result);
                self.levels.get_mut(&path).expect("a level is not inside itself").listing = Some(result);
            }
            if reading.inside {
                self.read_inside(&path);
            }
            if let Some(inside) = reading.again {
                self.read(&path, inside);
            }
        }
        if changed {
            self.rebuild(arrived);
        }
        changed
    }
    /// The first entry that "Show more" brought, if it is still selected.
    fn arrived(&self, folder: &Path, result: &Result<Listing, &'static str>) -> Option<PathBuf> {
        let row = self.rows.get(self.selected)?;
        if row.kind != RowKind::More || row.path != folder {
            return None;
        }
        let before = self.levels.get(folder)?.listing.as_ref()?.as_ref().ok()?.entries().count();
        result.as_ref().ok()?.entries().nth(before).map(|entry| folder.join(&entry.name))
    }
    /// Folders that are no longer in `folder` do not come back open.
    fn forget_missing(&mut self, folder: &Path, result: &Result<Listing, &'static str>) {
        let Ok(listing) = result else { return };
        let names: HashSet<&OsStr> =
            listing.folders.iter().filter(|entry| !entry.link).map(|entry| entry.name.as_os_str()).collect();
        let inside = self.levels.keys().filter(|path| path.parent() == Some(folder));
        let missing: Vec<_> =
            inside.filter(|path| path.file_name().is_none_or(|name| !names.contains(name))).cloned().collect();
        if !missing.is_empty() {
            self.levels.retain(|path, _| !missing.iter().any(|gone| path.starts_with(gone)));
        }
    }
    /// Read every visible level again, each one after the folder it is in, so
    /// that a drive that does not answer costs one read.
    pub fn refresh(&mut self) {
        if let Some(root) = self.root.clone() {
            self.read(&root, true);
        }
    }
    fn read_inside(&mut self, folder: &Path) {
        if !self.levels.get(folder).is_some_and(|level| level.open && matches!(level.listing, Some(Ok(_)))) {
            return;
        }
        let inside = self.levels.iter().filter(|(path, level)| level.open && path.parent() == Some(folder));
        let inside: Vec<_> = inside.map(|(path, _)| path.clone()).collect();
        for path in inside {
            self.read(&path, true);
        }
    }
    /// A file was saved at `path`: read its folder again if it is shown.
    pub fn saved(&mut self, path: &Path) {
        if let Some(parent) = path.parent()
            && self.levels.get(parent).is_some_and(|level| level.open)
            && !self.rows.iter().any(|row| row.path == path)
        {
            self.read(parent, false);
        }
    }
    pub fn select(&mut self, row: usize) {
        if row < self.rows.len() {
            self.selected = row;
        }
    }
    pub fn step(&mut self, delta: isize) {
        self.selected = self.selected.saturating_add_signed(delta).min(self.rows.len().saturating_sub(1));
    }
    /// Right (`open`) and Left. Left on a file or a closed folder goes to the
    /// folder it is in.
    pub fn fold(&mut self, open: bool) -> Outcome {
        let Some(row) = self.rows.get(self.selected) else { return Outcome::Done };
        match row.kind {
            RowKind::Folder { open: is } if is != open => return self.toggle(self.selected),
            RowKind::Folder { .. } if open => self.step(1),
            _ if !open => self.selected = row.parent.unwrap_or(self.selected),
            _ => {}
        }
        Outcome::Done
    }
    /// Enter or a click: fold a folder, show more entries, or open a file.
    pub fn activate(&mut self, index: usize) -> Outcome {
        let Some(row) = self.rows.get(index) else { return Outcome::Done };
        self.selected = index;
        match row.kind {
            RowKind::File => return Outcome::Open(row.path.clone()),
            RowKind::Folder { .. } => return self.toggle(index),
            RowKind::LinkedFolder => {
                return Outcome::Say("This is a link to another folder. Use Open Folder to see its files".into());
            }
            RowKind::More => {
                let path = row.path.clone();
                if let Some(level) = self.levels.get_mut(&path) {
                    level.limit += PAGE;
                    self.read(&path, false);
                }
            }
            RowKind::Note(_) => {}
        }
        Outcome::Done
    }
    fn toggle(&mut self, index: usize) -> Outcome {
        let path = self.rows[index].path.clone();
        if self.rows[index].kind == (RowKind::Folder { open: true }) {
            // Folders inside keep their state for the next time.
            self.levels.get_mut(&path).expect("an open folder has a level").open = false;
        } else {
            let shown: Vec<_> = self.rows.iter().filter(|row| row.kind == RowKind::Folder { open: true }).collect();
            if shown.len() >= MAX_OPEN {
                return Outcome::Say(format!("{MAX_OPEN} folders are open in the list. Close one to open another"));
            }
            let inside = self.levels.iter().filter(|(inner, level)| level.open && inner.starts_with(&path));
            if shown.len() + inside.count() >= MAX_OPEN {
                self.levels.retain(|inner, _| !inner.starts_with(&path));
            }
            if self.levels.len() >= MAX_LEVELS {
                let shown: HashSet<_> = shown.into_iter().map(|row| &row.path).chain(&self.root).collect();
                self.levels.retain(|path, _| shown.contains(path));
            }
            self.levels.entry(path.clone()).or_insert_with(Level::new).open = true;
            // Opening always reads again; the last content stays visible.
            self.read(&path, true);
        }
        self.rebuild(None);
        Outcome::Done
    }
    fn read(&mut self, path: &Path, inside: bool) {
        let (true, Some(workers), Some(level)) = (self.shown, &mut self.workers, self.levels.get_mut(path)) else {
            return;
        };
        if let Some(reading) = &mut level.reading {
            reading.again = Some(inside || reading.again == Some(true));
            return;
        }
        self.next += 1;
        level.reading = Some(Reading { id: self.next, inside, again: None });
        workers.send(Request { path: path.to_owned(), limit: level.limit, id: self.next });
    }
    /// Flatten the open levels. Proportional to the entries shown, which are
    /// bounded per level, and only after a change. Selects `next`, or else keeps
    /// the selection on its entry, whatever moved around it.
    fn rebuild(&mut self, next: Option<PathBuf>) {
        let selected = self.rows.get(self.selected).map(|row| (row.path.clone(), row.kind));
        let mut rows = Vec::new();
        if let Some(root) = &self.root {
            self.flatten(root, None, &mut rows);
        }
        self.rows = rows;
        let own = |kind| !matches!(kind, RowKind::More | RowKind::Note(_));
        let same =
            |path: PathBuf, kind| self.rows.iter().position(|row| row.path == path && own(row.kind) == own(kind));
        let kept = match next {
            Some(path) => same(path, RowKind::File),
            None => selected.and_then(|(path, kind)| same(path, kind)),
        };
        self.selected = kept.unwrap_or(self.selected.min(self.rows.len().saturating_sub(1)));
    }
    fn flatten(&self, folder: &Path, parent: Option<usize>, rows: &mut Vec<Row>) {
        let Some(level) = self.levels.get(folder).filter(|level| level.open) else { return };
        let depth = parent.map_or(0, |row| rows[row].depth + 1);
        let row = |path: PathBuf, name, kind| Row { path, name, depth, kind, parent, position: 0, siblings: 1 };
        let note = |text| row(folder.to_owned(), String::new(), RowKind::Note(text));
        let listing = match &level.listing {
            None => return rows.push(note("Reading…")),
            Some(Err(problem)) => return rows.push(note(problem)),
            Some(Ok(listing)) if listing.entries().next().is_none() => return rows.push(note("Empty")),
            Some(Ok(listing)) => listing,
        };
        let siblings = listing.entries().count() + usize::from(listing.more);
        let named = |entry: &Entry| (folder.join(&entry.name), display_text(&entry.name.to_string_lossy()));
        for (position, entry) in listing.entries().enumerate() {
            let (path, name) = named(entry);
            let kind = match (position < listing.folders.len(), entry.link) {
                (false, _) => RowKind::File,
                (true, true) => RowKind::LinkedFolder,
                (true, false) => RowKind::Folder { open: self.levels.get(&path).is_some_and(|level| level.open) },
            };
            let inside = (kind == RowKind::Folder { open: true }).then(|| path.clone());
            rows.push(Row { position, siblings, ..row(path, name, kind) });
            if let Some(path) = inside {
                self.flatten(&path, Some(rows.len() - 1), rows);
            }
        }
        if listing.more {
            let more = row(folder.to_owned(), "Show more".into(), RowKind::More);
            rows.push(Row { position: siblings - 1, siblings, ..more });
        }
    }
}
impl Level {
    fn new() -> Self {
        Self { open: true, limit: PAGE, listing: None, reading: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::Condvar,
        time::{Duration, Instant},
    };

    struct Fixture {
        root: PathBuf,
        list: FolderList,
        wakes: mpsc::Receiver<()>,
    }
    impl Fixture {
        fn new(name: &str, files: &[&str]) -> Self {
            let root = std::env::temp_dir().join(format!("kwil-folder-list-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            for file in files {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "").unwrap();
            }
            let (tx, wakes) = mpsc::channel();
            let tx = Mutex::new(tx);
            let list = FolderList::new(move || {
                let _ = tx.lock().unwrap().send(());
            });
            Self { root, list, wakes }
        }
        /// Take exactly this many answers, each one as it arrives.
        fn settle(&mut self, answers: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            for _ in 0..answers {
                self.wakes.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("a finished read");
                self.list.worker_ready();
            }
        }
        fn quiet(&self) -> bool {
            self.wakes.recv_timeout(Duration::from_millis(50)).is_err()
        }
        /// Reads that `action` causes, all of them finished.
        fn reads(&mut self, action: impl FnOnce(&mut FolderList), expected: usize) {
            let before = self.list.next;
            action(&mut self.list);
            self.settle(expected);
            assert_eq!((self.list.next - before) as usize, expected);
            assert!(self.list.levels.values().all(|level| level.reading.is_none()));
        }
        fn shown(&self) -> Vec<String> {
            let row = |row: &Row| {
                let mark = match &row.kind {
                    RowKind::Folder { open: true } => "v ",
                    RowKind::Folder { open: false } => "> ",
                    RowKind::LinkedFolder => "@ ",
                    RowKind::File => "",
                    RowKind::More => "+ ",
                    RowKind::Note(text) => return format!("{}({text})", "  ".repeat(row.depth)),
                };
                format!("{}{mark}{}", "  ".repeat(row.depth), row.name)
            };
            self.list.rows().iter().map(row).collect()
        }
        fn at(&self, name: &str) -> usize {
            self.list.rows().iter().position(|row| row.name == name).unwrap_or_else(|| panic!("no row {name}"))
        }
        fn selected(&self) -> &str {
            &self.list.rows()[self.list.selected()].name
        }
        fn click(&mut self, name: &str) -> Outcome {
            self.list.activate(self.at(name))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.list.close();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn lists_folders_first_reads_one_level_and_shows_ignored_files_too() {
        let files = ["b.txt", "A.txt", "src/main.rs", "src/deep/x.rs", "docs/a.md", ".git/config", "out/tmp.o", ".env"];
        let mut f = Fixture::new("order", &files);
        fs::write(f.root.join(".gitignore"), "out/\n.env\n").unwrap();
        f.list.open(f.root.clone(), &[]).unwrap();
        assert_eq!(f.shown(), ["(Reading…)"], "opening never reads on the caller's thread");
        f.settle(1);
        assert_eq!(f.shown(), ["> docs", "> out", "> src", ".env", ".gitignore", "A.txt", "b.txt"]);
        assert_eq!(f.list.levels.len(), 1, "nothing below the first level was read");
        assert_eq!(f.click("src"), Outcome::Done);
        f.settle(1);
        assert_eq!(f.shown()[2..6], ["v src", "  > deep", "  main.rs", ".env"]);
        let rows = f.list.rows();
        let place = |name: &str| (rows[f.at(name)].parent, rows[f.at(name)].position, rows[f.at(name)].siblings);
        assert_eq!((place("src"), place(".env")), ((None, 2, 7), (None, 3, 7)));
        assert_eq!((place("deep"), place("main.rs")), ((Some(2), 0, 2), (Some(2), 1, 2)));
        assert_eq!(f.click("main.rs"), Outcome::Open(f.root.join("src/main.rs")));
        assert_eq!(f.click("src"), Outcome::Done);
        assert_eq!(f.shown(), ["> docs", "> out", "> src", ".env", ".gitignore", "A.txt", "b.txt"]);
    }

    #[test]
    fn keyboard_moves_folds_and_keeps_the_selection_through_a_refresh() {
        let mut f = Fixture::new("keys", &["src/a.rs", "src/b.rs", "z.txt"]);
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        f.list.step(-5);
        assert_eq!(f.list.selected(), 0);
        f.list.fold(true);
        f.settle(1);
        f.list.fold(true);
        f.list.step(1);
        assert_eq!(f.selected(), "b.rs");
        fs::write(f.root.join("src/a0.rs"), "").unwrap();
        fs::write(f.root.join("a-folderless.txt"), "").unwrap();
        f.reads(FolderList::refresh, 2);
        assert_eq!(f.shown(), ["v src", "  a.rs", "  a0.rs", "  b.rs", "a-folderless.txt", "z.txt"]);
        assert_eq!(f.selected(), "b.rs", "the selection stays on its entry");
        f.list.fold(false);
        assert_eq!(f.selected(), "src", "Left steps out to the folder");
        f.list.fold(false);
        assert_eq!(f.shown(), ["> src", "a-folderless.txt", "z.txt"]);
        f.list.step(99);
        assert_eq!(f.list.selected(), 2);
        f.list.fold(false);
        assert_eq!(f.list.selected(), 2, "there is nothing above the first level");
    }

    #[test]
    fn show_more_goes_on_at_the_first_new_entry() {
        let names: Vec<String> = (0..PAGE * 2 + 20).map(|n| format!("f{n:05}")).collect();
        let mut f = Fixture::new("large", &names.iter().map(String::as_str).collect::<Vec<_>>());
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        assert_eq!(f.list.rows().len(), PAGE + 1);
        assert_eq!(f.list.rows()[PAGE - 1].name, names[PAGE - 1], "the first names, not random ones");
        let more = |list: &mut FolderList| {
            list.activate(PAGE);
            list.refresh();
        };
        f.reads(more, 2);
        assert_eq!((f.list.rows().len(), &f.list.rows()[PAGE * 2].kind), (PAGE * 2 + 1, &RowKind::More));
        assert_eq!((f.list.selected(), f.selected()), (PAGE, names[PAGE].as_str()), "not the next Show more");
        // Somewhere else by the time the entries arrive: the selection stays.
        f.list.activate(PAGE * 2);
        f.list.select(3);
        f.settle(1);
        assert_eq!(f.selected(), names[3]);
        assert_eq!(f.list.rows().len(), names.len(), "no row is left over once everything is shown");
    }

    #[test]
    fn open_folders_are_restored_and_vanished_ones_are_not_read_or_saved() {
        let mut f = Fixture::new("restore", &["a/b/c.txt", "gone/x.txt", "t.txt"]);
        let outside = f.root.parent().unwrap().to_owned();
        let saved = [f.root.join("a"), f.root.join("a/b"), f.root.join("gone"), f.root.join("never"), outside];
        let root = f.root.clone();
        f.reads(|list| list.open(root, &saved).unwrap(), 4);
        assert_eq!(f.shown(), ["v a", "  v b", "    c.txt", "v gone", "  x.txt", "t.txt"]);
        assert_eq!(f.list.expanded(), saved[..3], "only folders that are there and in this folder");
        fs::remove_dir_all(f.root.join("gone")).unwrap();
        f.reads(FolderList::refresh, 3);
        assert_eq!(f.shown(), ["v a", "  v b", "    c.txt", "t.txt"]);
        assert_eq!(f.list.expanded(), saved[..2]);
        f.list.close();
        assert!(f.list.rows().is_empty() && f.list.root().is_none() && f.list.expanded().is_empty());
    }

    #[test]
    fn a_folder_that_was_away_for_a_moment_comes_back_as_it_was() {
        let mut f = Fixture::new("away", &["a/x.txt", "t.txt"]);
        let open = [f.root.join("a")];
        f.list.open(f.root.clone(), &open).unwrap();
        f.settle(1);
        assert_eq!(f.list.expanded(), open, "saved before it could be read again");
        f.settle(1);
        let before = f.shown();
        let away = f.root.with_extension("away");
        fs::rename(&f.root, &away).unwrap();
        f.reads(FolderList::refresh, 1);
        assert_eq!(f.shown(), [format!("({GONE})")]);
        assert_eq!(f.list.expanded(), open, "nor does the saved session forget it");
        fs::rename(&away, &f.root).unwrap();
        fs::write(f.root.join("a/y.txt"), "").unwrap();
        f.reads(FolderList::refresh, 2);
        assert_eq!(f.shown(), [&before[..2], &["  y.txt".to_owned()], &before[2..]].concat());
    }

    #[test]
    fn only_visible_folders_count_for_the_limit_and_reaching_it_is_said() {
        let files: Vec<String> = (0..=MAX_OPEN).map(|n| format!("a/s{n:02}/x.txt")).chain(["z/y.txt".into()]).collect();
        let mut f = Fixture::new("limit", &files.iter().map(String::as_str).collect::<Vec<_>>());
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        f.click("a");
        f.settle(1);
        for n in 0..MAX_OPEN - 1 {
            assert_eq!(f.click(&format!("s{n:02}")), Outcome::Done);
            f.settle(1);
        }
        let rows = f.shown();
        let last = format!("s{:02}", MAX_OPEN);
        assert!(matches!(f.click(&last), Outcome::Say(text) if text.contains("64 folders are open")));
        assert!(matches!(f.list.fold(true), Outcome::Say(_)), "the same with the keyboard");
        assert_eq!(f.shown(), rows);
        f.click("a");
        assert!(f.list.expanded().is_empty(), "nothing inside a closed folder is saved");
        assert_eq!(f.click("z"), Outcome::Done);
        f.settle(1);
        assert_eq!(f.shown(), ["> a", "v z", "  y.txt"]);
        f.reads(FolderList::refresh, 2);
        // Too much was open in it: it opens again, and the folders in it are closed.
        f.click("a");
        f.settle(1);
        assert_eq!(f.list.expanded(), [f.root.join("a"), f.root.join("z")]);
        assert_eq!(f.list.rows().len(), MAX_OPEN + 1 + 3);
    }

    /// Folders called `slow` answer only while this is open, like a lost drive.
    static ANSWERS: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
    fn slow(folder: &Path, limit: usize, cancel: &Cancellation) -> io::Result<Listing> {
        if folder.ends_with("slow") {
            let guard = ANSWERS.1.wait_while(ANSWERS.0.lock().unwrap(), |open| !*open).unwrap();
            drop(guard);
        }
        list(folder, limit, cancel)
    }

    #[test]
    fn a_folder_that_does_not_answer_holds_up_no_other_and_is_asked_only_once_more() {
        let mut f = Fixture::new("slow", &["slow/x.txt", "quick/y.txt", "other/z.txt"]);
        f.list.source = slow;
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        f.click("slow");
        f.click("quick");
        f.settle(1);
        assert_eq!(f.shown(), ["> other", "v quick", "  y.txt", "v slow", "  (Reading…)"]);
        let reads = f.list.next;
        for _ in 0..10 {
            f.list.refresh();
            f.settle(2);
            while !f.quiet() {
                f.list.worker_ready();
            }
        }
        let asked = |f: &Fixture| f.list.levels[&f.root.join("slow")].reading.as_ref().map(|now| (now.id, now.again));
        assert_eq!(asked(&f), Some((2, Some(true))), "one read runs and one waits");
        assert_eq!(f.list.next - reads, 20, "the others were read again each time");
        // Another folder does not wait for it either.
        let other = f.root.join("other");
        f.list.open(other, &[]).unwrap();
        f.settle(1);
        assert_eq!(f.shown(), ["z.txt"]);
        *ANSWERS.0.lock().unwrap() = true;
        ANSWERS.1.notify_all();
        f.reads(FolderList::refresh, 1);
        assert_eq!(f.shown(), ["z.txt"], "an answer for the last folder changes nothing");
    }

    #[test]
    fn many_refreshes_of_one_folder_are_two_reads() {
        let mut f = Fixture::new("queue", &["t.txt"]);
        f.list.open(f.root.clone(), &[]).unwrap();
        for _ in 0..10 {
            f.list.refresh();
        }
        f.settle(2);
        assert_eq!(f.list.next, 2);
        assert!(f.quiet());
    }

    #[test]
    fn a_hidden_list_reads_nothing_until_it_appears() {
        let mut f = Fixture::new("hidden", &["a/x.txt"]);
        let open = [f.root.join("a")];
        f.list.set_shown(false);
        f.list.open(f.root.clone(), &open).unwrap();
        f.list.refresh();
        f.list.saved(&f.root.join("new.txt"));
        assert_eq!(f.list.next, 0);
        assert_eq!(f.list.expanded(), open, "what was open is still known");
        f.reads(|list| list.set_shown(true), 2);
        assert_eq!(f.shown(), ["v a", "  x.txt"]);
        f.reads(|list| list.set_shown(true), 0);
    }

    #[test]
    fn a_new_file_appears_after_saving() {
        let mut f = Fixture::new("saved", &["a.txt"]);
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        let new = f.root.join("new.txt");
        fs::write(&new, "").unwrap();
        f.reads(|list| list.saved(&new), 1);
        assert_eq!(f.shown(), ["a.txt", "new.txt"]);
        f.reads(|list| list.saved(&new), 0);
        assert!(f.quiet(), "a listed file causes no read");
    }

    #[test]
    fn a_linked_folder_is_shown_but_never_opened() {
        fn linked(_: &Path, _: usize, _: &Cancellation) -> io::Result<Listing> {
            let folders = vec![Entry { name: "loop".into(), link: true }];
            Ok(Listing { folders, files: vec![Entry { name: "linked.txt".into(), link: true }], more: false })
        }
        let mut f = Fixture::new("links", &[]);
        f.list.source = linked;
        // Also not when the session remembers it as an open folder.
        f.list.open(f.root.clone(), &[f.root.join("loop")]).unwrap();
        f.settle(1);
        assert_eq!(f.shown(), ["@ loop", "linked.txt"]);
        assert!(f.list.expanded().is_empty());
        assert!(matches!(f.click("loop"), Outcome::Say(text) if text.contains("link to another folder")));
        assert_eq!(f.list.fold(true), Outcome::Done);
        assert_eq!(f.shown(), ["@ loop", "linked.txt"]);
        assert_eq!(f.click("linked.txt"), Outcome::Open(f.root.join("linked.txt")), "a file opens through its link");
    }

    #[test]
    fn a_folder_that_cannot_be_read_says_why_in_plain_words() {
        let mut f = Fixture::new("problem", &[]);
        f.list.open(f.root.join("missing"), &[]).unwrap();
        f.settle(1);
        assert_eq!(f.shown(), ["(Folder is gone)"]);
        let of = |kind| problem(&f.root, &io::Error::from(kind));
        assert_eq!(of(io::ErrorKind::PermissionDenied), "No access");
        assert_eq!(of(io::ErrorKind::TimedOut), "Drive not reachable");
        assert_eq!(of(io::ErrorKind::Other), "Cannot be read");
        #[cfg(windows)]
        {
            for code in [21, 53, 64] {
                assert_eq!(problem(&f.root, &io::Error::from_raw_os_error(code)), "Drive not reachable");
            }
            // The path is not found because its whole volume is missing.
            let volume = Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\folder");
            let error = list(volume, PAGE, &Cancellation::default()).unwrap_err();
            assert_eq!(problem(volume, &error), "Drive not reachable");
        }
    }
}
