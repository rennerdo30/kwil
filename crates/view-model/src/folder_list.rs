//! The open folder as a plain list: folders first, then files, one level read
//! at a time. All directory reads run on one worker thread that starts with the
//! first opened folder; this model only keeps bounded names and metadata.
//!
//! There is no polling and no recursive watch. A level is read again when it is
//! expanded, when the window gets the focus back, and when Kwil itself saved a
//! file into it.
use crate::palette_session::display_text;
use kwil_core_workspace::catalogue::{Cancellation, Listing, list};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

/// Entries one level shows before "Show more", and what each click adds.
pub const PAGE: usize = 500;
/// Folders kept open, in the list and in the saved session.
pub const MAX_OPEN: usize = kwil_core_workspace::session::MAX_FOLDERS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    Folder {
        open: bool,
    },
    File,
    /// More entries exist in `path` than the list shows.
    More,
    /// The level is being read, is empty or could not be read.
    Note(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Native path; `name` is display text only.
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub kind: RowKind,
}

struct Level {
    open: bool,
    limit: usize,
    listing: Option<Result<Listing, String>>,
    /// Newest request for this level; an older answer is dropped.
    request: u64,
}

struct Request {
    path: PathBuf,
    limit: usize,
    id: u64,
}
type Answer = (PathBuf, u64, io::Result<Listing>);

struct Worker {
    requests: mpsc::Sender<Request>,
    answers: mpsc::Receiver<Answer>,
    cancel: Cancellation,
}
impl Worker {
    fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        let (requests, incoming) = mpsc::channel::<Request>();
        let (outgoing, answers) = mpsc::channel();
        let cancel = Cancellation::default();
        let stop = cancel.clone();
        std::thread::Builder::new().name("kwil-folder-list".into()).spawn(move || {
            while let Ok(request) = incoming.recv() {
                if stop.is_cancelled() {
                    return;
                }
                let result = list(&request.path, request.limit, &stop);
                if outgoing.send((request.path, request.id, result)).is_err() {
                    return;
                }
                wake();
            }
        })?;
        Ok(Self { requests, answers, cancel })
    }
}
impl Drop for Worker {
    /// Ends the thread after its current read. Never joins: a slow network
    /// folder must not block the input thread.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub struct FolderList {
    wake: Arc<dyn Fn() + Send + Sync>,
    worker: Option<Worker>,
    root: Option<PathBuf>,
    levels: BTreeMap<PathBuf, Level>,
    rows: Vec<Row>,
    selected: usize,
    next: u64,
}

impl FolderList {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            wake: Arc::new(wake),
            worker: None,
            root: None,
            levels: BTreeMap::new(),
            rows: Vec::new(),
            selected: 0,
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
    /// Open folders below the root, for the saved session.
    pub fn expanded(&self) -> Vec<PathBuf> {
        let root = self.root.as_deref();
        let open = self.levels.iter().filter(|(path, level)| level.open && Some(path.as_path()) != root);
        open.map(|(path, _)| path.clone()).take(MAX_OPEN).collect()
    }
    /// Show another folder. `expanded` restores folders that were open.
    pub fn open(&mut self, root: PathBuf, expanded: &[PathBuf]) -> io::Result<()> {
        if self.root.as_ref() == Some(&root) {
            self.refresh();
            return Ok(());
        }
        if self.worker.is_none() {
            self.worker = Some(Worker::spawn(self.wake.clone())?);
        }
        self.levels.clear();
        self.selected = 0;
        self.root = Some(root.clone());
        self.expand(root.clone());
        for path in expanded.iter().filter(|path| path.starts_with(&root)).take(MAX_OPEN) {
            self.expand(path.clone());
        }
        self.rebuild();
        Ok(())
    }
    pub fn close(&mut self) {
        self.worker = None;
        self.root = None;
        self.levels.clear();
        self.rows.clear();
        self.selected = 0;
    }
    /// Take finished reads after a worker wake. True when the list changed.
    pub fn worker_ready(&mut self) -> bool {
        let Some(worker) = &self.worker else { return false };
        let mut changed = false;
        while let Ok((path, id, result)) = worker.answers.try_recv() {
            let root = self.root.as_deref() == Some(path.as_path());
            let Some(level) = self.levels.get_mut(&path).filter(|level| level.request == id) else { continue };
            let result = result.map_err(|error| error.to_string());
            if level.listing.as_ref() == Some(&result) {
                continue;
            }
            changed = true;
            if result.is_err() && !root && level.listing.is_some() {
                // Deleted or renamed since it was read; its parent is read too.
                self.levels.remove(&path);
            } else {
                level.listing = Some(result);
            }
        }
        if changed {
            self.rebuild();
        }
        changed
    }
    /// Read every visible level again: the window got the focus back.
    pub fn refresh(&mut self) {
        let open: Vec<_> = self.levels.iter().filter(|(_, level)| level.open).map(|(path, _)| path.clone()).collect();
        for path in open {
            self.request(&path);
        }
    }
    /// A file was saved at `path`: read its folder again if it is shown.
    pub fn saved(&mut self, path: &Path) {
        if let Some(parent) = path.parent()
            && self.levels.get(parent).is_some_and(|level| level.open)
            && !self.rows.iter().any(|row| row.path == path)
        {
            self.request(parent);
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
    pub fn fold(&mut self, open: bool) {
        let Some(row) = self.rows.get(self.selected) else { return };
        match row.kind {
            RowKind::Folder { open: is } if is != open => self.toggle(self.selected),
            RowKind::Folder { .. } if open => self.step(1),
            _ if !open => {
                let depth = row.depth;
                if let Some(parent) = self.rows[..self.selected].iter().rposition(|row| row.depth < depth) {
                    self.selected = parent;
                }
            }
            _ => {}
        }
    }
    /// Enter or a click: fold a folder, show more entries, or return the file
    /// to open.
    pub fn activate(&mut self, index: usize) -> Option<PathBuf> {
        let row = self.rows.get(index)?;
        self.selected = index;
        match row.kind {
            RowKind::File => return Some(row.path.clone()),
            RowKind::Folder { .. } => self.toggle(index),
            RowKind::More => {
                let path = row.path.clone();
                if let Some(level) = self.levels.get_mut(&path) {
                    level.limit += PAGE;
                    self.request(&path);
                }
            }
            RowKind::Note(_) => {}
        }
        None
    }
    fn toggle(&mut self, index: usize) {
        let path = self.rows[index].path.clone();
        match self.levels.get_mut(&path).filter(|level| level.open) {
            // Folders inside keep their state for the next time.
            Some(level) => level.open = false,
            None => self.expand(path),
        }
        self.rebuild();
    }
    /// Opening a level always reads it again; the last content stays visible.
    fn expand(&mut self, path: PathBuf) {
        let open = self.levels.values().filter(|level| level.open).count();
        if open > MAX_OPEN && !self.levels.contains_key(&path) {
            return;
        }
        let level =
            self.levels.entry(path.clone()).or_insert(Level { open: true, limit: PAGE, listing: None, request: 0 });
        level.open = true;
        self.request(&path);
    }
    fn request(&mut self, path: &Path) {
        let (Some(worker), Some(level)) = (&self.worker, self.levels.get_mut(path)) else { return };
        self.next += 1;
        level.request = self.next;
        let _ = worker.requests.send(Request { path: path.to_owned(), limit: level.limit, id: self.next });
    }
    /// Flatten the open levels. Proportional to the entries shown, which are
    /// bounded per level, and only after a change.
    fn rebuild(&mut self) {
        let selected = self.rows.get(self.selected).map(|row| (row.path.clone(), row.kind.clone()));
        let mut rows = Vec::new();
        if let Some(root) = &self.root {
            self.flatten(root, 0, &mut rows);
        }
        self.rows = rows;
        // Keep the selection on the same entry, whatever moved around it.
        let same = |(path, kind): (PathBuf, RowKind)| {
            let class = std::mem::discriminant(&kind);
            self.rows.iter().position(|row| row.path == path && std::mem::discriminant(&row.kind) == class)
        };
        let last = self.rows.len().saturating_sub(1);
        self.selected = selected.and_then(same).unwrap_or(self.selected.min(last));
    }
    fn flatten(&self, folder: &Path, depth: usize, rows: &mut Vec<Row>) {
        let Some(level) = self.levels.get(folder).filter(|level| level.open) else { return };
        let note = |text: &str| Row {
            path: folder.to_owned(),
            name: String::new(),
            depth,
            kind: RowKind::Note(text.to_owned()),
        };
        let listing = match &level.listing {
            None => return rows.push(note("Reading…")),
            Some(Err(error)) => return rows.push(note(error)),
            Some(Ok(listing)) => listing,
        };
        for name in &listing.folders {
            let path = folder.join(name);
            let open = self.levels.get(&path).is_some_and(|level| level.open);
            let name = display_text(&name.to_string_lossy());
            rows.push(Row { path: path.clone(), name, depth, kind: RowKind::Folder { open } });
            self.flatten(&path, depth + 1, rows);
        }
        for name in &listing.files {
            let row_name = display_text(&name.to_string_lossy());
            rows.push(Row { path: folder.join(name), name: row_name, depth, kind: RowKind::File });
        }
        if listing.more {
            rows.push(Row { path: folder.to_owned(), name: "Show more".into(), depth, kind: RowKind::More });
        } else if listing.folders.is_empty() && listing.files.is_empty() {
            rows.push(note("Empty"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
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
            let tx = std::sync::Mutex::new(tx);
            let list = FolderList::new(move || {
                let _ = tx.lock().unwrap().send(());
            });
            Self { root, list, wakes }
        }
        /// Take answers until none is outstanding.
        fn settle(&mut self, answers: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            for _ in 0..answers {
                self.wakes.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("a finished read");
            }
            self.list.worker_ready();
        }
        fn shown(&self) -> Vec<String> {
            let row = |row: &Row| {
                let mark = match &row.kind {
                    RowKind::Folder { open: true } => "v ",
                    RowKind::Folder { open: false } => "> ",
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
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.list.close();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn lists_folders_first_reads_one_level_and_hides_what_the_file_finder_hides() {
        let files = ["b.txt", "A.txt", "src/main.rs", "src/deep/x.rs", "docs/a.md", ".git/config", "out/tmp.o", ".env"];
        let mut f = Fixture::new("order", &files);
        fs::write(f.root.join(".gitignore"), "out/\n").unwrap();
        f.list.open(f.root.clone(), &[]).unwrap();
        assert_eq!(f.shown(), ["(Reading…)"], "opening never reads on the caller's thread");
        f.settle(1);
        assert_eq!(f.shown(), ["> docs", "> src", ".env", ".gitignore", "A.txt", "b.txt"]);
        assert_eq!(f.list.levels.len(), 1, "nothing below the first level was read");
        assert_eq!(f.list.activate(f.at("src")), None);
        f.settle(1);
        assert_eq!(f.shown()[1..5], ["v src", "  > deep", "  main.rs", ".env"]);
        assert_eq!(f.list.activate(f.at("main.rs")), Some(f.root.join("src/main.rs")));
        assert_eq!(f.list.activate(f.at("src")), None);
        assert_eq!(f.shown(), ["> docs", "> src", ".env", ".gitignore", "A.txt", "b.txt"]);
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
        assert_eq!(f.list.rows()[f.list.selected()].name, "b.rs");
        fs::write(f.root.join("src/a0.rs"), "").unwrap();
        fs::write(f.root.join("a-folderless.txt"), "").unwrap();
        f.list.refresh();
        f.settle(2);
        assert_eq!(f.shown(), ["v src", "  a.rs", "  a0.rs", "  b.rs", "a-folderless.txt", "z.txt"]);
        assert_eq!(f.list.rows()[f.list.selected()].name, "b.rs", "the selection stays on its entry");
        f.list.fold(false);
        assert_eq!(f.list.rows()[f.list.selected()].name, "src", "Left steps out to the folder");
        f.list.fold(false);
        assert_eq!(f.shown(), ["> src", "a-folderless.txt", "z.txt"]);
        f.list.step(99);
        assert_eq!(f.list.selected(), 2);
    }

    #[test]
    fn a_large_folder_shows_a_page_and_more_on_request() {
        let names: Vec<String> = (0..PAGE * 2 + 20).map(|n| format!("f{n:05}")).collect();
        let mut f = Fixture::new("large", &names.iter().map(String::as_str).collect::<Vec<_>>());
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        assert_eq!(f.list.rows().len(), PAGE + 1);
        assert_eq!(f.list.rows()[PAGE - 1].name, format!("f{:05}", PAGE - 1), "the first names, not random ones");
        f.list.activate(PAGE);
        f.settle(1);
        assert_eq!((f.list.rows().len(), &f.list.rows()[PAGE * 2].kind), (PAGE * 2 + 1, &RowKind::More));
        f.list.activate(PAGE * 2);
        f.settle(1);
        assert_eq!(f.list.rows().len(), names.len(), "no row is left over once everything is shown");
    }

    #[test]
    fn open_folders_are_restored_and_vanished_ones_are_dropped() {
        let mut f = Fixture::new("restore", &["a/b/c.txt", "gone/x.txt", "t.txt"]);
        let outside = f.root.parent().unwrap().to_owned();
        let saved = [f.root.join("a"), f.root.join("a/b"), f.root.join("gone"), outside];
        f.list.open(f.root.clone(), &saved).unwrap();
        f.settle(4);
        assert_eq!(f.shown(), ["v a", "  v b", "    c.txt", "v gone", "  x.txt", "t.txt"]);
        assert_eq!(f.list.expanded(), saved[..3], "a path outside the folder is not opened");
        fs::remove_dir_all(f.root.join("gone")).unwrap();
        f.list.refresh();
        f.settle(4);
        assert_eq!(f.shown(), ["v a", "  v b", "    c.txt", "t.txt"]);
        assert_eq!(f.list.expanded(), saved[..2]);
        f.list.close();
        assert!(f.list.rows().is_empty() && f.list.root().is_none() && f.list.expanded().is_empty());
    }

    #[test]
    fn a_new_file_appears_after_saving_and_a_missing_folder_says_so() {
        let mut f = Fixture::new("saved", &["a.txt"]);
        f.list.open(f.root.clone(), &[]).unwrap();
        f.settle(1);
        let new = f.root.join("new.txt");
        fs::write(&new, "").unwrap();
        f.list.saved(&new);
        f.settle(1);
        assert_eq!(f.shown(), ["a.txt", "new.txt"]);
        f.list.saved(&new);
        assert!(f.wakes.recv_timeout(Duration::from_millis(50)).is_err(), "a listed file causes no read");
        f.list.open(f.root.join("missing"), &[]).unwrap();
        f.settle(1);
        assert!(matches!(&f.list.rows()[0].kind, RowKind::Note(text) if !text.is_empty()));
    }
}
