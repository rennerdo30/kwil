//! Read-only comparison. A single worker owns inputs, diff and on-demand word
//! refinement; the UI retains at most one capped page, never file text.
use crate::Workspace;
use kwil_core_commands::settings::CompareSettings;
use kwil_core_diff::{self as diff, LineSource};
use kwil_core_text::{Snapshot, TextFile};
use std::{
    io,
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

pub use diff::Kind;
const PAGE_ROWS: usize = 128;
const ROW_BYTES: usize = 4096;
mod large;

enum ActiveState {
    Capped(Box<State>),
    Large(Box<large::LargeState>),
}
impl ActiveState {
    fn open(
        left: Snapshot,
        path: PathBuf,
        cancel: &diff::CancellationToken,
        stop: &AtomicBool,
        settings: &CompareSettings,
        visible_rows: usize,
    ) -> Result<Self, String> {
        match State::open(left.clone(), path.clone(), cancel, stop, settings) {
            Ok(mut state) => {
                state.visible_rows = visible_rows.clamp(1, PAGE_ROWS);
                Ok(Self::Capped(Box::new(state)))
            }
            Err(error) if error == failure(diff::DiffError::TooLarge) => {
                large::LargeState::open(left, path, stop, settings).map(|state| Self::Large(Box::new(state)))
            }
            Err(error) => Err(error),
        }
    }
    fn action(&mut self, action: Action, cancel: &diff::CancellationToken, stop: &AtomicBool) -> Result<(), String> {
        match self {
            Self::Capped(state) => state.action(action, cancel),
            Self::Large(state) => state.action(action, stop),
        }
    }
    fn page(&mut self, cancel: &diff::CancellationToken, stop: &AtomicBool) -> Result<Page, String> {
        match self {
            Self::Capped(state) => state.page(cancel),
            Self::Large(state) => state.page(stop),
        }
    }
}

#[derive(Default)]
pub struct Session {
    worker: Option<Worker>,
    pub page: Option<Page>,
    pub open: bool,
    pub(crate) prompt: bool,
    source: Option<(u64, u64, u64)>,
    busy: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pub notice: String,
    /// Compare with Saved: the saved file is on the left and the editor on the
    /// right, so new text reads as added. Compare Files keeps the active tab
    /// on the left and the picked file on the right.
    pub against_saved: bool,
    visible_rows: Option<usize>,
}
pub struct Page {
    pub rows: Vec<Row>,
    pub top: usize,
    pub total: usize,
    pub changes: usize,
    pub ignore_whitespace: bool,
    pub collapsed: bool,
    pub right_title: String,
}
pub struct Row {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub kind: Kind,
    pub text: [Vec<u8>; 2],
    pub words: [Vec<Range<usize>>; 2],
    pub hidden: usize,
}
impl Page {
    /// Shows the comparison from the other side: what was removed is added.
    fn mirror(&mut self) {
        for row in &mut self.rows {
            std::mem::swap(&mut row.left, &mut row.right);
            row.text.swap(0, 1);
            row.words.swap(0, 1);
            row.kind = match row.kind {
                Kind::Insert => Kind::Delete,
                Kind::Delete => Kind::Insert,
                kind => kind,
            };
        }
    }
}
impl Row {
    pub fn collapsed_label(&self) -> String {
        format!(
            "… {} unchanged {} (click or Enter to expand)",
            self.hidden,
            if self.hidden == 1 { "line" } else { "lines" }
        )
    }
}
enum Request {
    /// Editor text, other file, settings, visible rows, other file on the left.
    Start(Snapshot, PathBuf, CompareSettings, usize, bool),
    Action(Action),
    Close,
}
#[derive(Clone, Copy)]
pub enum Action {
    Scroll(i64),
    Next,
    Previous,
    Whitespace,
    Unchanged,
    /// Display position of a collapsed row in the currently published page.
    Expand(usize),
}
struct Worker {
    tx: mpsc::SyncSender<Request>,
    rx: mpsc::Receiver<Result<Option<Page>, String>>,
    cancel: diff::CancellationToken,
    stop: Arc<AtomicBool>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.stop.store(true, Ordering::Relaxed);
        // Dropping tx wakes recv. Inputs and any private files retire on worker.
    }
}
struct Input(Snapshot);
impl LineSource for Input {
    fn line_count(&self) -> usize {
        self.0.line_count().min(usize::MAX as u64) as usize
    }
    fn line<'a>(&'a self, index: usize, scratch: &mut Vec<u8>) -> Result<diff::Line<'a>, diff::DiffError> {
        let read = |e: kwil_core_text::ReadError| diff::DiffError::Read(io::Error::other(e).kind());
        let start = self
            .0
            .line_start(index as u64)
            .map_err(read)?
            .ok_or(diff::DiffError::Read(io::ErrorKind::UnexpectedEof))?;
        let end = self.0.line_start(index as u64 + 1).map_err(read)?.unwrap_or(self.0.len());
        if end - start > diff::MAX_LINE_BYTES as u64 {
            return Err(diff::DiffError::TooLarge);
        }
        scratch.clear();
        for chunk in self.0.chunks(start..end).map_err(|e| diff::DiffError::Read(e.kind()))? {
            scratch.extend_from_slice(&chunk.map_err(read)?);
        }
        Ok(diff::Line::Scratch)
    }
}
struct State {
    left: Input,
    right: Input,
    backing: Option<crate::document_worker::PreparedDecodedDocument>,
    model: diff::Comparison,
    segments: Vec<diff::DisplaySegment>,
    total_rows: usize,
    visible_rows: usize,
    options: diff::Options,
    collapsed: bool,
    context: usize,
    top: usize,
    title: String,
}
impl Drop for State {
    fn drop(&mut self) {
        self.right.0 = Snapshot::default();
        if let Some(prepared) = self.backing.take() {
            drop(prepared.document);
            if let Err(error) = prepared.backing.try_retire() {
                // Retain the precise cleanup paths inside the error for diagnosis.
                eprintln!("{}", error.with_cause(io::Error::other("Compare backing retirement failed")));
            }
        }
    }
}
fn failure(error: diff::DiffError) -> String {
    match error {
        diff::DiffError::TooLarge => {
            "Comparison exceeds the diff limits (262,144 total lines, 1 MiB per line, 64 MiB total text)".into()
        }
        diff::DiffError::Cancelled => "Comparison cancelled".into(),
        diff::DiffError::Read(kind) => format!("Couldn't read the file to compare: {kind}"),
    }
}
impl State {
    fn open(
        left: Snapshot,
        path: PathBuf,
        cancel: &diff::CancellationToken,
        stop: &AtomicBool,
        settings: &CompareSettings,
    ) -> Result<Self, String> {
        if left.len() > diff::MAX_SCANNED_BYTES as u64 || left.line_count() > diff::MAX_LINES as u64 {
            return Err(failure(diff::DiffError::TooLarge));
        }
        let file = TextFile::open_saved_version(&path).map_err(|e| format!("Compare: {e}"))?;
        if left.len().saturating_add(file.len()) > diff::MAX_SCANNED_BYTES as u64 {
            return Err(failure(diff::DiffError::TooLarge));
        }
        let prepared = crate::document_worker::prepare_decoded_document(
            path.clone(),
            file,
            None,
            &std::env::temp_dir(),
            stop,
            |_| Ok(()),
        )
        .map_err(|e| format!("Compare: {e}"))?;
        let mut state = Self {
            left: Input(left),
            right: Input(prepared.document.snapshot()),
            backing: Some(prepared),
            model: diff::Comparison::default(),
            segments: Vec::new(),
            total_rows: 0,
            visible_rows: PAGE_ROWS,
            options: diff::Options {
                whitespace: if settings.ignore_whitespace { diff::Whitespace::All } else { diff::Whitespace::Exact },
                ..Default::default()
            },
            collapsed: settings.collapse_unchanged,
            context: settings.context_lines as usize,
            top: 0,
            title: path.file_name().unwrap_or_default().to_string_lossy().chars().take(100).collect(),
        };
        state.recompute(cancel)?;
        state.top =
            state.display_index(state.model.hunks.first().map_or(0, |h| h.rows.start.saturating_sub(state.context)));
        Ok(state)
    }
    fn recompute(&mut self, cancel: &diff::CancellationToken) -> Result<(), String> {
        self.model = diff::compare(&self.left, &self.right, &self.options, cancel).map_err(failure)?;
        self.rebuild();
        Ok(())
    }
    fn rebuild(&mut self) {
        self.segments = if self.collapsed {
            self.model.collapsed(self.context)
        } else {
            vec![diff::DisplaySegment::Rows(0..self.model.row_count())]
        };
        self.total_rows = self
            .segments
            .iter()
            .map(|s| match s {
                diff::DisplaySegment::Rows(r) => r.len(),
                _ => 1,
            })
            .sum();
        self.top = self.top.min(self.total_rows.saturating_sub(1));
    }
    fn total(&self) -> usize {
        self.total_rows
    }
    fn display_row(&self, mut index: usize) -> (usize, usize) {
        for segment in &self.segments {
            let (range, hidden) = match segment {
                diff::DisplaySegment::Rows(r) => (r, false),
                diff::DisplaySegment::Collapsed(r) => (r, true),
            };
            let len = if hidden { 1 } else { range.len() };
            if index < len {
                return (range.start + if hidden { 0 } else { index }, if hidden { range.len() } else { 0 });
            }
            index -= len;
        }
        (self.model.row_count(), 0)
    }
    fn display_index(&self, row: usize) -> usize {
        let mut index = 0;
        for s in &self.segments {
            match s {
                diff::DisplaySegment::Rows(r) if r.contains(&row) => return index + row - r.start,
                diff::DisplaySegment::Collapsed(r) if r.contains(&row) => return index,
                diff::DisplaySegment::Rows(r) => index += r.len(),
                _ => index += 1,
            }
        }
        0
    }
    fn action(&mut self, action: Action, cancel: &diff::CancellationToken) -> Result<(), String> {
        match action {
            Action::Scroll(delta) => {
                self.top = self.top.saturating_add_signed(delta as isize).min(self.total().saturating_sub(1))
            }
            Action::Next | Action::Previous => {
                let row = self.display_row(self.top).0;
                let hunk = if matches!(action, Action::Next) {
                    self.model.next_hunk(row)
                } else {
                    self.model.previous_hunk(row)
                };
                if let Some(hunk) = hunk {
                    self.top = self.display_index(hunk.rows.start);
                }
            }
            Action::Whitespace => {
                self.options.whitespace = if self.options.whitespace == diff::Whitespace::Exact {
                    diff::Whitespace::All
                } else {
                    diff::Whitespace::Exact
                };
                self.recompute(cancel)?;
            }
            Action::Unchanged => {
                let row = self.display_row(self.top).0;
                self.collapsed = !self.collapsed;
                self.rebuild();
                self.top = self.display_index(row);
            }
            Action::Expand(index) => {
                let (row, hidden) = self.display_row(index);
                // Expansion changes only the projection of immutable alignment.
                if hidden > 0
                    && let Some(segment) = self
                        .segments
                        .iter_mut()
                        .find(|segment| matches!(segment, diff::DisplaySegment::Collapsed(r) if r.start == row))
                {
                    *segment = diff::DisplaySegment::Rows(row..row + hidden);
                    self.total_rows = self.total_rows.saturating_add(hidden - 1);
                }
            }
        }
        Ok(())
    }
    fn page(&self, cancel: &diff::CancellationToken) -> Result<Page, String> {
        let mut rows = Vec::with_capacity(PAGE_ROWS.min(self.total_rows.saturating_sub(self.top)));
        // Walk `segments` once starting at `self.top` instead of rescanning from 0 per row.
        let mut remaining = self.top;
        let mut emitted = 0usize;
        let limit = PAGE_ROWS.min(self.total_rows.saturating_sub(self.top));
        for segment in &self.segments {
            if emitted >= limit {
                break;
            }
            let (range, collapsed) = match segment {
                diff::DisplaySegment::Rows(r) => (r, false),
                diff::DisplaySegment::Collapsed(r) => (r, true),
            };
            let seg_len = if collapsed { 1 } else { range.len() };
            if remaining >= seg_len {
                remaining -= seg_len;
                continue;
            }
            let start_in_seg = remaining;
            remaining = 0;
            let take = (seg_len - start_in_seg).min(limit - emitted);
            for step in 0..take {
                let (at, hidden) =
                    if collapsed { (range.start, range.len()) } else { (range.start + start_in_seg + step, 0) };
                let Some(row) = self.model.row(at) else {
                    emitted = limit;
                    break;
                };
                let mut text = [Vec::new(), Vec::new()];
                if hidden == 0 {
                    for (side, line) in [row.left, row.right].into_iter().enumerate() {
                        if let Some(line) = line {
                            let input = if side == 0 { &self.left } else { &self.right };
                            let start = input.0.line_start(line as u64).map_err(|e| e.to_string())?.unwrap();
                            let end = input
                                .0
                                .line_start(line as u64 + 1)
                                .map_err(|e| e.to_string())?
                                .unwrap_or(input.0.len());
                            for chunk in
                                input.0.chunks(start..end.min(start + ROW_BYTES as u64)).map_err(|e| e.to_string())?
                            {
                                text[side].extend_from_slice(&chunk.map_err(|e| e.to_string())?);
                            }
                            while text[side].last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
                                text[side].pop();
                            }
                        }
                    }
                }
                let words = if hidden == 0 && emitted < self.visible_rows && row.kind == Kind::Modify {
                    self.model.refine(at, &self.left, &self.right, cancel).map_err(failure)?
                } else {
                    None
                };
                let words = words.map_or_else(|| [Vec::new(), Vec::new()], |w| [w.left, w.right]);
                rows.push(Row { left: row.left, right: row.right, kind: row.kind, text, words, hidden });
                emitted += 1;
            }
        }
        Ok(Page {
            rows,
            top: self.top,
            total: self.total_rows,
            changes: self.model.hunks.len(),
            ignore_whitespace: self.options.whitespace != diff::Whitespace::Exact,
            collapsed: self.collapsed,
            right_title: self.title.clone(),
        })
    }
}
impl Session {
    pub fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
    }
    fn worker(&mut self) -> io::Result<&mut Worker> {
        if self.worker.is_none() {
            let wake = self.wake.clone().unwrap_or_else(|| Arc::new(|| {}));
            let (tx, requests) = mpsc::sync_channel(1);
            let (results, rx) = mpsc::sync_channel(1);
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let cancel = diff::CancellationToken::default();
            let cancelled = cancel.clone();
            std::thread::Builder::new().name("kwil-compare".into()).spawn(move || {
                let mut state: Option<ActiveState> = None;
                let mut mirrored = false;
                while let Ok(request) = requests.recv() {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = match request {
                        Request::Start(snapshot, path, settings, visible_rows, other_left) => {
                            state = None;
                            mirrored = other_left;
                            ActiveState::open(snapshot, path, &cancelled, &stopped, &settings, visible_rows)
                                .map(|s| state = Some(s))
                        }
                        Request::Action(action) => {
                            state.as_mut().map_or(Ok(()), |s| s.action(action, &cancelled, &stopped))
                        }
                        Request::Close => {
                            state = None;
                            Ok(())
                        }
                    }
                    .and_then(|()| state.as_mut().map(|s| s.page(&cancelled, &stopped)).transpose())
                    .map(|mut page| {
                        if let Some(page) = page.as_mut().filter(|_| mirrored) {
                            page.mirror();
                        }
                        page
                    });
                    if result.is_err() {
                        state = None;
                    }
                    if results.send(result).is_err() {
                        break;
                    }
                    wake();
                }
            })?;
            self.worker = Some(Worker { tx, rx, cancel, stop });
        }
        Ok(self.worker.as_mut().unwrap())
    }
    fn send(&mut self, request: Request) -> io::Result<()> {
        if self.busy {
            return Err(io::Error::other("Still comparing; try again in a moment"));
        }
        self.worker()?.tx.try_send(request).map_err(|_| io::Error::other("Compare is unavailable"))?;
        self.busy = true;
        Ok(())
    }
    pub fn action(&mut self, action: Action) {
        if let Err(e) = self.send(Request::Action(action)) {
            self.notice = e.to_string();
        }
    }
    /// Expand a page-relative row. Busy requests are rejected rather than
    /// applying coordinates from an old page to a newer projection.
    pub fn expand_row(&mut self, index: usize) {
        if let Some(page) = &self.page
            && page.rows.get(index).is_some_and(|row| row.hidden > 0)
        {
            self.action(Action::Expand(page.top + index));
        }
    }
    pub fn close(&mut self) {
        self.open = false;
        self.page = None;
        self.source = None;
        // A busy result is discarded in poll, then the input retires on worker.
        if !self.busy && self.worker.is_some() {
            let _ = self.send(Request::Close);
        }
    }
    fn poll(&mut self, source: Option<(u64, u64, u64)>) -> bool {
        let invalidated = self.open && self.source != source;
        if invalidated {
            self.close();
        }
        let Some(result) = self.worker.as_ref().and_then(|w| w.rx.try_recv().ok()) else { return invalidated };
        self.busy = false;
        if !self.open {
            if result.as_ref().is_ok_and(|p| p.is_some()) {
                let _ = self.send(Request::Close);
            }
            return true;
        }
        match result {
            Ok(page) => {
                self.page = page;
                self.notice.clear();
            }
            Err(error) => {
                self.page = None;
                self.notice = error;
            }
        }
        true
    }
    pub fn header(&self) -> String {
        if !self.notice.is_empty() {
            return self.notice.clone();
        }
        match &self.page {
            None => "Comparing…  Esc closes".into(),
            Some(p) => {
                let sides = if self.against_saved {
                    format!("{}: saved file | editor", p.right_title)
                } else {
                    format!("Editor | {}", p.right_title)
                };
                let count = match p.changes {
                    0 => "no differences".into(),
                    1 => "1 change".into(),
                    n => format!("{n} changes"),
                };
                let whitespace = if p.ignore_whitespace { " | whitespace ignored" } else { "" };
                let unchanged = if p.collapsed { " | unchanged lines hidden" } else { "" };
                format!("{sides} | {count}{whitespace}{unchanged} | F7 next  Shift+F7 previous  Esc closes")
            }
        }
    }
}
impl Workspace {
    fn compare_identity(&self) -> Option<(u64, u64, u64)> {
        Some((self.active_id().0, self.input_epoch(), self.editor()?.document().revision()))
    }
    pub fn poll_compare(&mut self) -> bool {
        let source = self.compare_identity();
        self.compare.poll(source)
    }
    pub(crate) fn compare_path(&mut self, path: PathBuf) -> io::Result<()> {
        self.start_compare(path, false)
    }
    fn start_compare(&mut self, path: PathBuf, against_saved: bool) -> io::Result<()> {
        let source =
            self.compare_identity().ok_or_else(|| io::Error::other("Wait for the current tab to finish opening"))?;
        let snapshot = self.editor().unwrap().document().snapshot();
        let settings = self.editor().unwrap().settings.compare.clone();
        let visible_rows = self.compare.visible_rows.unwrap_or_else(|| self.rows()).clamp(1, PAGE_ROWS);
        self.compare.send(Request::Start(snapshot, path, settings, visible_rows, against_saved))?;
        self.compare.open = true;
        self.compare.source = Some(source);
        self.compare.page = None;
        self.compare.notice.clear();
        self.compare.against_saved = against_saved;
        Ok(())
    }
    pub fn compare_command(&mut self, id: &str) -> bool {
        if !id.starts_with("compare.") {
            return false;
        }
        let result = match id {
            "compare.files" if self.file_prompt().is_some() => {
                Err(io::Error::other("Finish or cancel the file prompt first"))
            }
            "compare.files" => self.file_command("file.open").map(|_| self.compare.prompt = true),
            "compare.saved" => self
                .editor()
                .and_then(|e| e.document().path().map(std::path::Path::to_path_buf))
                .ok_or_else(|| io::Error::other("Save the current tab before comparing with disk"))
                .and_then(|path| self.start_compare(path, true)),
            "compare.close" => {
                self.compare.close();
                Ok(())
            }
            _ if !self.compare.open => Err(io::Error::other("Start Compare Files or Compare with Saved first")),
            _ => {
                let action = match id {
                    "compare.nextChange" => Action::Next,
                    "compare.previousChange" => Action::Previous,
                    "compare.toggleIgnoreWhitespace" => Action::Whitespace,
                    "compare.toggleUnchanged" => Action::Unchanged,
                    _ => return false,
                };
                self.compare.action(action);
                Ok(())
            }
        };
        let notice = result
            .err()
            .map_or_else(|| if self.compare.open { self.compare.header() } else { String::new() }, |e| e.to_string());
        self.set_notice(notice);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommandArgs, View};
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new(bytes: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!(
                "kwil-compare-{}-{}.txt",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).unwrap();
        }
    }
    fn workspace(text: &str) -> Workspace {
        let mut view = Workspace::new(View::new(None)).unwrap();
        view.execute("edit.insert", &CommandArgs { text: Some(text.into()), ..Default::default() }, 1).unwrap();
        view
    }
    #[test]
    fn compare_above_line_limit_publishes_files_and_saved_buffer() {
        let text = (0..diff::MAX_LINES / 2 + 1).map(|n| format!("row {n:06} same word\n")).collect::<String>();
        let fixture = Fixture::new(text.as_bytes());
        let file = TextFile::open_saved_version(&fixture.0).unwrap();
        let backing = kwil_core_text::decoded_backing::DecodedBacking::prepare(
            &file,
            kwil_core_text::decoded_backing::Interpretation::new(kwil_core_text::encoding::Encoding::UTF8, 0).unwrap(),
            &std::env::temp_dir(),
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut buffer = kwil_core_text::Buffer::from_decoded(backing.snapshot()).unwrap();
        buffer.insert(0, b"changed ").unwrap();
        buffer.insert(130_000 * 21 + 8, b"   ").unwrap();
        let mut session = Session::default();
        session
            .send(Request::Start(buffer.snapshot(), fixture.0.clone(), CompareSettings::default(), PAGE_ROWS, false))
            .unwrap();
        let result = session.worker.as_ref().unwrap().rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        let page = result.expect("above-limit saved buffer must compare").unwrap();
        assert_eq!(page.changes, 2);
        assert_eq!(page.rows[0].text, [b"changed row 000000 same word".to_vec(), b"row 000000 same word".to_vec()]);
        assert!(!page.rows[0].words[0].is_empty());
        assert!(page.rows.iter().any(|r| r.hidden > 100_000));
        assert!(page.rows.len() <= PAGE_ROWS);
        session.busy = false;
        session.send(Request::Action(Action::Next)).unwrap();
        let next = session
            .worker
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(next.rows[0].left, Some(130_000));
        session.busy = false;
        session.send(Request::Action(Action::Previous)).unwrap();
        let previous = session
            .worker
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(previous.rows[0].left, Some(0));
        session.busy = false;
        session.send(Request::Action(Action::Whitespace)).unwrap();
        let ignored = session
            .worker
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(ignored.changes, 1);
        assert!(ignored.ignore_whitespace);
        let hidden = ignored.rows.iter().position(|r| r.hidden > 0).unwrap();
        session.busy = false;
        session.send(Request::Action(Action::Expand(ignored.top + hidden))).unwrap();
        let expanded = session
            .worker
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(expanded.total > 100_000);
        assert_eq!(expanded.rows.len(), PAGE_ROWS);
        // Compare two independent files through the same shared worker.
        let other = Fixture::new(format!("other {text}").as_bytes());
        let original = kwil_core_text::Buffer::from_file(TextFile::open_saved_version(&fixture.0).unwrap()).unwrap();
        session.busy = false;
        session
            .send(Request::Start(original.snapshot(), other.0.clone(), CompareSettings::default(), PAGE_ROWS, false))
            .unwrap();
        let files = session
            .worker
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(files.changes, 1);
        assert_eq!(files.rows[0].text, [b"row 000000 same word".to_vec(), b"other row 000000 same word".to_vec()]);
        assert!(!files.rows[0].words[1].is_empty());
        session.busy = false;
        session.send(Request::Close).unwrap();
        assert!(
            session
                .worker
                .as_ref()
                .unwrap()
                .rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&fixture.0).unwrap(), text.as_bytes());
        drop(session);
        drop(buffer);
        assert!(backing.try_retire().is_ok());
    }
    #[test]
    fn compare_above_line_length_limit_is_exact_and_paged() {
        let fixture = Fixture::new(&vec![b'a'; diff::MAX_LINE_BYTES + 1]);
        let file = TextFile::open_saved_version(&fixture.0).unwrap();
        let mut buffer = kwil_core_text::Buffer::from_file(file).unwrap();
        buffer.insert(0, b"changed ").unwrap();
        let mut session = Session::default();
        session
            .send(Request::Start(buffer.snapshot(), fixture.0.clone(), CompareSettings::default(), PAGE_ROWS, false))
            .unwrap();
        let result = session.worker.as_ref().unwrap().rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        let page = result.expect("a long line must compare without copying it into RAM").unwrap();
        assert_eq!(page.changes, 1);
        assert_eq!(page.rows[0].kind, Kind::Modify);
        assert_eq!(page.rows[0].text[0].len(), ROW_BYTES);
        assert_eq!(page.rows[0].text[1].len(), ROW_BYTES);
        assert!(!page.rows[0].words[0].is_empty());
        session.busy = false;
        session.send(Request::Close).unwrap();
        assert!(
            session
                .worker
                .as_ref()
                .unwrap()
                .rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
                .unwrap()
                .is_none()
        );
        drop(session);
    }
    #[test]
    fn compare_header_pluralizes_change_count() {
        let mut session = Session::default();
        for (changes, expected) in [(0, "no differences"), (1, "1 change"), (2, "2 changes")] {
            session.page = Some(Page {
                rows: Vec::new(),
                top: 0,
                total: 0,
                changes,
                ignore_whitespace: false,
                collapsed: true,
                right_title: "saved.txt".into(),
            });
            assert_eq!(
                session.header(),
                format!(
                    "Editor | saved.txt | {expected} | unchanged lines hidden | F7 next  Shift+F7 previous  Esc closes"
                )
            );
        }
    }
    #[test]
    fn compare_defaults_collapse_with_context_and_navigation_stays_on_changes() {
        let text = (0..40).map(|n| format!("line {n}\n")).collect::<String>();
        let fixture = Fixture::new(text.as_bytes());
        let view = workspace(&text.replace("line 2\n", "changed two\n").replace("line 30\n", "changed thirty\n"));
        let cancel = diff::CancellationToken::default();
        let mut state = State::open(
            view.editor().unwrap().document().snapshot(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &CompareSettings::default(),
        )
        .unwrap();
        let page = state.page(&cancel).unwrap();
        assert!(page.collapsed, "compare settings default to collapsed unchanged regions");
        assert!(page.rows.iter().any(|r| r.hidden == 21));
        let index = page.rows.iter().position(|r| r.hidden == 21).unwrap();
        let before = page.total;
        let hunks = state.model.hunks.clone();
        state.action(Action::Expand(page.top + index), &cancel).unwrap();
        let expanded = state.page(&cancel).unwrap();
        assert_eq!(expanded.total, before + 20);
        assert_eq!(expanded.rows[index].left, Some(6));
        assert_eq!(expanded.rows[index + 20].left, Some(26));
        assert!(expanded.rows.iter().any(|r| r.hidden > 0), "other collapsed regions stay closed");
        assert_eq!(state.model.hunks, hunks, "projection changes preserve alignment");
        state.action(Action::Next, &cancel).unwrap();
        assert_eq!(state.display_row(state.top).0, 2);
        state.action(Action::Next, &cancel).unwrap();
        assert_eq!(state.display_row(state.top).0, 30);
        state.action(Action::Previous, &cancel).unwrap();
        assert_eq!(state.display_row(state.top).0, 2);
        let settings = CompareSettings { context_lines: 1, ..Default::default() };
        let compact = State::open(
            view.editor().unwrap().document().snapshot(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &settings,
        )
        .unwrap();
        assert!(compact.page(&cancel).unwrap().rows.iter().any(|r| r.hidden == 25));
        let shown = State::open(
            view.editor().unwrap().document().snapshot(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &CompareSettings { collapse_unchanged: false, ..settings },
        )
        .unwrap();
        assert!(shown.page(&cancel).unwrap().rows.iter().all(|r| r.hidden == 0));
    }
    #[test]
    fn compare_page_refines_words_only_within_visible_viewport() {
        let mut left_text = String::new();
        let mut right_text = String::new();
        for n in 0..20 {
            left_text.push_str(&format!("old word {n}\n"));
            right_text.push_str(&format!("new word {n}\n"));
        }
        let fixture = Fixture::new(right_text.as_bytes());
        let view = workspace(&left_text);
        let cancel = diff::CancellationToken::default();
        let mut state = State::open(
            view.editor().unwrap().document().snapshot(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &CompareSettings { collapse_unchanged: false, ..Default::default() },
        )
        .unwrap();
        state.visible_rows = 4;
        let page = state.page(&cancel).unwrap();
        assert!(page.rows.len() >= 20);
        for (i, row) in page.rows.iter().take(20).enumerate() {
            assert_eq!(row.kind, Kind::Modify);
            if i < 4 {
                assert!(!row.words[0].is_empty(), "visible row {i} must have word diff");
            } else {
                assert!(row.words[0].is_empty() && row.words[1].is_empty(), "offscreen row {i} must skip refine");
            }
        }
    }
    #[test]
    fn compare_page_aligns_words_and_navigates_collapsed_changes() {
        let fixture = Fixture::new(b"head\nold word\n2\n3\n4\n5\n6\n7\n8\n9\nold tail\n");
        let view = workspace("head\nnew word\n2\n3\n4\n5\n6\n7\n8\n9\nnew tail\n");
        let cancel = diff::CancellationToken::default();
        let mut state = State::open(
            view.editor().unwrap().document().snapshot(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &CompareSettings::default(),
        )
        .unwrap();
        let page = state.page(&cancel).unwrap();
        assert_eq!(page.changes, 2);
        assert_eq!(page.rows[1].kind, Kind::Modify);
        assert_eq!(page.rows[1].text, [b"new word".to_vec(), b"old word".to_vec()]);
        assert!(!page.rows[1].words[0].is_empty());
        state.action(Action::Next, &cancel).unwrap();
        assert_eq!(state.top, 1);
        state.action(Action::Next, &cancel).unwrap();
        assert_eq!(state.display_row(state.top).0, 10);
        state.action(Action::Previous, &cancel).unwrap();
        assert_eq!(state.top, 1);
        state.action(Action::Unchanged, &cancel).unwrap();
        assert!(state.page(&cancel).unwrap().rows.iter().all(|r| r.hidden == 0));
        state.action(Action::Unchanged, &cancel).unwrap();
        assert!(state.page(&cancel).unwrap().rows.iter().any(|r| r.hidden > 0));
        state.action(Action::Next, &cancel).unwrap();
        assert_eq!(state.display_row(state.top).0, 10);
    }
    #[test]
    fn compare_whitespace_and_admission_do_not_change_sources() {
        let fixture = Fixture::new(b"same word\n");
        let view = workspace("same   word\n");
        let snapshot = view.editor().unwrap().document().snapshot();
        let cancel = diff::CancellationToken::default();
        let mut state = State::open(
            snapshot.clone(),
            fixture.0.clone(),
            &cancel,
            &AtomicBool::new(false),
            &CompareSettings::default(),
        )
        .unwrap();
        assert_eq!(state.model.hunks.len(), 1);
        state.action(Action::Whitespace, &cancel).unwrap();
        assert!(state.model.hunks.is_empty());
        state.action(Action::Whitespace, &cancel).unwrap();
        assert_eq!(state.model.hunks.len(), 1);
        let mut original = Vec::new();
        snapshot.write_to(&mut original).unwrap();
        assert_eq!(original, b"same   word\n");
        assert_eq!(std::fs::read(&fixture.0).unwrap(), b"same word\n");
        let oversized = workspace(&"\n".repeat(diff::MAX_LINES));
        assert!(
            State::open(
                oversized.editor().unwrap().document().snapshot(),
                fixture.0.clone(),
                &cancel,
                &AtomicBool::new(false),
                &CompareSettings::default()
            )
            .err()
            .unwrap()
            .contains("diff limits")
        );
    }
    #[test]
    fn compare_with_saved_puts_new_text_on_the_right_as_added() {
        let fixture = Fixture::new(b"same\nold\ngone\n");
        let mut session = Session::default();
        let mut page = |other_left| {
            let editor = workspace("added\nsame\nnew\n").editor().unwrap().document().snapshot();
            let settings = CompareSettings { collapse_unchanged: false, ..Default::default() };
            session.send(Request::Start(editor, fixture.0.clone(), settings, PAGE_ROWS, other_left)).unwrap();
            let result = session.worker.as_ref().unwrap().rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
            session.busy = false;
            result.unwrap().unwrap()
        };
        let (files, saved) = (page(false), page(true));
        let added = saved.rows.iter().find(|row| row.text[1] == b"added").expect("new text is on the right");
        assert_eq!((added.kind, added.left, added.right), (Kind::Insert, None, Some(0)));
        for (file, saved) in files.rows.iter().zip(&saved.rows) {
            assert_eq!((file.left, file.right), (saved.right, saved.left));
            assert_eq!((&file.text[0], &file.text[1]), (&saved.text[1], &saved.text[0]));
            assert_eq!((&file.words[0], &file.words[1]), (&saved.words[1], &saved.words[0]));
        }
    }
    #[test]
    fn the_saved_command_shows_the_file_left_and_the_editor_right() {
        let fixture = Fixture::new(b"one\ntwo\n");
        let file = kwil_core_workspace::open_for_editing(&fixture.0).unwrap();
        file.build_index(1).unwrap();
        let mut view = Workspace::new(View::new(Some((fixture.0.clone(), file)))).unwrap();
        let (tx, rx) = mpsc::channel();
        view.compare.set_wake(Arc::new(move || {
            let _ = tx.send(());
        }));
        view.execute("edit.insert", &CommandArgs { text: Some("new\n".into()), ..Default::default() }, 1).unwrap();
        assert!(view.compare_command("compare.saved"));
        rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        assert!(view.poll_compare() && view.compare.against_saved);
        let page = view.compare.page.as_ref().unwrap();
        let added = page.rows.iter().find(|row| row.text[1] == b"new").expect("typed text is on the right");
        assert_eq!((added.kind, added.left, added.right), (Kind::Insert, None, Some(0)));
    }
    #[test]
    fn compare_open_prompt_preserves_tab_and_discards_closed_completion() {
        let fixture = Fixture::new(b"disk\n");
        let mut view = workspace("buffer\n");
        view.compare_command("compare.close");
        assert!(view.compare.worker.is_none(), "closing an absent comparison must not start a worker");
        let (tx, rx) = mpsc::channel();
        view.compare.set_wake(Arc::new(move || {
            let _ = tx.send(());
        }));
        let document = view.active_id();
        assert!(view.compare_command("compare.saved"));
        assert!(view.status_text().contains("Save the current tab"));
        view.compare_command("compare.files");
        view.file_prompt_mut().unwrap().text = fixture.0.to_string_lossy().into();
        view.submit_file_prompt().unwrap();
        assert_eq!(view.active_id(), document);
        view.compare.close();
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        view.poll_compare();
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        view.poll_compare();
        assert!(!view.compare.open);
        assert!(view.compare.page.is_none());
        assert_eq!(view.session().tabs().len(), 1);
    }
}
