//! Viewport, layout model, decorations; frontend-independent.
//!
//! Both frontends (GUI and TUI) drive the same `View`: it owns the open
//! file, the visible line range and the status text, and reports what a
//! change needs redrawn so the frontend can present only that.

use kwil_core_text::{Snapshot, TextFile};
use std::path::PathBuf;

pub mod compare_session;
mod document;
pub mod editing_aids;
mod editor;
pub mod grid;
pub mod hex;
pub mod hex_actions;
pub mod hex_session;
pub mod highlight_session;
pub mod highlighting;
pub mod language_selection;
pub mod palette_session;
mod search_open;
pub mod search_panel;
pub mod search_results;
pub mod search_session;
pub mod settings_panels;
pub mod settings_session;
pub mod theme_session;
pub mod visual_rows;
mod workspace;
pub use workspace::workspace_document;
pub use workspace::workspace_wrap;
#[cfg(test)]
mod cleanup_test_support;
pub mod wrap_host;
pub mod wrap_session;
#[cfg(test)]
mod wrap_tests;
pub use workspace::{
    EditorInputTicket, FilePrompt, FilePromptKind, NativeFilePrompt, TabAction, TabArea, TabGeometry, TabMetrics,
    TabSlot, Workspace, WorkspaceInitRefusal,
};
pub mod document_worker;
pub use kwil_core_workspace::session::DocumentId as SessionDocumentId;
#[cfg(test)]
mod tests;
mod text;
pub use document::{Document, DocumentEncoding, DocumentLineEnding};
pub use editor::receipts::{ByteReplacement, EditKind, EditObserver, EditReceipt, SnapshotInsert};
pub use editor::visual::{
    ChargedDamage, CommitFailure, PrepareFailure, PrepareFault, PreparedVisualCommit, PublishedVisualCursor,
    RetiredVisualState, VisualEditorState,
};
pub use editor::{
    Clipboard, ClipboardData, CommandArgs, CommandResult, CommandStatus, Cursor, Editor, Motion, SelectionSize,
};
pub use editor::{EditObserverRefusal, EditObserverRefusalReason};
pub use editor::{LineChange, LineRun, MATCH_SCAN_BYTES, TEXT_COMMAND_BYTES, TextCommand};
pub use editor::{SaveCompletionRefusal, SaveCompletionRefusalReason};

/// A message from a worker thread for the status bar (update notices,
/// errors). Frontends turn it into a wake-up of their event loop.
pub type Notify = Box<dyn Fn(String) + Send + 'static>;

/// What a frontend must redraw after a model change.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Damage {
    /// Redraw everything (resize, jump further than one screen).
    pub full: bool,
    /// The text area moved by this many rows (positive = content moved up);
    /// frontends copy pixels or cells and redraw only `rows`.
    pub scroll: i64,
    /// Visible rows to redraw, relative to the top of the viewport.
    pub rows: Vec<usize>,
    pub status: bool,
}

/// Selects who owns body layout and its cache. This does not change the
/// document representation, command semantics or frontend modal ownership.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ViewBodyPolicy {
    /// View maintains the existing logical-line viewport and byte windows.
    #[default]
    LogicalLines,
    /// An external layout owner supplies prepared rows, including pending/error
    /// presentation. Legacy line accessors expose no fallback body in this mode.
    Prepared,
}

pub struct View {
    input_incarnation: std::sync::Arc<()>,
    file: Option<TextFile>,
    path: Option<PathBuf>,
    top: u64,
    rows: usize,
    body_policy: ViewBodyPolicy,
    lines: Vec<Vec<u8>>,
    line_offsets: Vec<u64>,
    line_sources: Vec<std::ops::Range<u64>>,
    notice: String,
    editor: Option<Editor>,
    pending_goto: Option<(u64, u64, bool)>,
    first_byte_column: u64,
    line_byte_limit: usize,
    // Worker-decoded read-only first block; never interpreted as edit bytes.
    preview: Option<Vec<u8>>,
    log_marks: std::collections::BTreeSet<u64>,
    cached_valid: bool,
    cached_top: u64,
    cached_rows: usize,
    cached_first_byte: u64,
    cached_byte_limit: usize,
    cached_doc_len: u64,
    cached_line_count: u64,
    cached_doc_revision: u64,
}

impl View {
    pub fn new(file: Option<(PathBuf, TextFile)>) -> View {
        let (path, file) = match file {
            Some((p, f)) => (Some(p), Some(f)),
            None => (None, None),
        };
        let editor = if file.is_none() { Some(Editor::new(Document::new())) } else { None };
        let mut view = View {
            input_incarnation: std::sync::Arc::new(()),
            file,
            path,
            top: 0,
            rows: 0,
            body_policy: ViewBodyPolicy::LogicalLines,
            lines: Vec::new(),
            line_offsets: Vec::new(),
            line_sources: Vec::new(),
            notice: String::new(),
            editor,
            pending_goto: None,
            first_byte_column: 0,
            line_byte_limit: 16 << 10,
            preview: None,
            log_marks: Default::default(),
            cached_valid: false,
            cached_top: 0,
            cached_rows: 0,
            cached_first_byte: 0,
            cached_byte_limit: 16 << 10,
            cached_doc_len: 0,
            cached_line_count: 0,
            cached_doc_revision: 0,
        };
        if view.file.as_ref().is_some_and(|file| file.index().is_some()) {
            view.index_ready();
        }
        view
    }

    /// Install a worker-rendered first block before full preparation/indexing.
    /// Resizes and horizontal windows only touch this immutable bounded cache.
    pub fn from_preview(path: PathBuf, file: TextFile, text: Vec<u8>) -> Self {
        let mut view = Self::new(None);
        view.editor = None;
        view.path = Some(path);
        view.file = Some(file);
        view.preview = Some(text);
        view
    }

    pub fn file(&self) -> Option<&TextFile> {
        self.file.as_ref()
    }

    pub fn is_log_document(&self) -> bool {
        self.path.as_deref().and_then(|path| kwil_core_syntax::detect(path, &[]))
            == Some(kwil_core_syntax::Language::Log)
    }

    pub fn log_marked(&self, line: u64) -> bool {
        self.log_marks.contains(&line)
    }

    /// Marks belong to this tab, in one-based original line coordinates.
    pub fn log_mark_command(&mut self, command: &str, line: Option<u64>) -> std::io::Result<Damage> {
        let editor = self.editor.as_ref().ok_or_else(|| std::io::Error::other("Log file is still opening"))?;
        let current = match line {
            Some(line) => line,
            None => editor.byte_position(editor.primary_cursor().head)?.0 + 1,
        };
        if command == "log.toggleMark" {
            let added = if self.log_marks.remove(&current) { false } else { self.log_marks.insert(current) };
            let mut damage = self.set_notice(format!("{} line {current}", if added { "Marked" } else { "Unmarked" }));
            if current > self.top && current - self.top <= self.rows as u64 {
                damage.rows.push((current - self.top - 1) as usize);
            }
            return Ok(damage);
        }
        let count = editor.document().snapshot().line_count();
        self.log_marks.retain(|&line| line <= count);
        let next = if command == "log.nextMark" {
            self.log_marks
                .range((std::ops::Bound::Excluded(current), std::ops::Bound::Unbounded))
                .next()
                .or_else(|| self.log_marks.first())
        } else {
            self.log_marks.range(..current).next_back().or_else(|| self.log_marks.last())
        }
        .copied();
        match next {
            Some(line) => {
                let result = self.execute(
                    "navigation.goToLine",
                    &CommandArgs { line: Some(line), column: Some(1), ..Default::default() },
                    1,
                )?;
                Ok(self.refresh_after_edit(result.damage))
            }
            None => Ok(self.set_notice("No marked log lines".into())),
        }
    }

    pub fn top(&self) -> u64 {
        self.top
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn body_policy(&self) -> ViewBodyPolicy {
        self.body_policy
    }

    /// The body owner sets this BEFORE resize, input or refresh. Prepared mode
    /// discards only legacy paint caches; it never maps a visual anchor through
    /// Editor's logical viewport. Commands and document metadata remain live.
    ///
    /// Switching back explicitly rebuilds current logical rows, even if edits
    /// produced no legacy damage while prepared. The external owner must still
    /// settle its own pages, intents and source holders before releasing them.
    pub fn set_body_policy(&mut self, policy: ViewBodyPolicy) -> Damage {
        if self.body_policy == policy {
            return Damage::default();
        }
        self.body_policy = policy;
        self.lines.clear();
        self.line_offsets.clear();
        self.line_sources.clear();
        self.cached_valid = false;
        if policy == ViewBodyPolicy::LogicalLines {
            self.top = self.editor.as_ref().map_or(self.top, |editor| editor.top()).min(self.max_top());
            if let Some(editor) = &mut self.editor {
                editor.set_viewport(self.top, self.rows);
            }
            self.reload();
        }
        Damage { full: true, status: true, ..Damage::default() }
    }

    /// The text cannot be wrapped: show it as it is, from `line` on or else
    /// from the line of the main cursor.
    pub fn show_unwrapped(&mut self, line: Option<u64>) -> Damage {
        let damage = self.set_body_policy(ViewBodyPolicy::LogicalLines);
        let cursor = || {
            let editor = self.editor.as_ref()?;
            editor.byte_position(editor.primary_cursor().head).ok().map(|position| position.0)
        };
        if let Some(line) = line.or_else(cursor) {
            self.scroll(i64::try_from(line).unwrap_or(i64::MAX / 2) - self.top as i64);
        }
        damage
    }

    /// Lines of the file, once the background index is ready.
    pub fn line_count(&self) -> Option<u64> {
        if let Some(editor) = &self.editor {
            return Some(editor.document().buffer().line_count());
        }
        if self.preview.is_some() {
            return None;
        }
        self.file.as_ref()?.index().map(|i| i.line_count())
    }

    /// Text of visible logical row `row` (without line ending). Prepared mode
    /// returns None, including while its external layout is pending or failed.
    pub fn line(&self, row: usize) -> Option<&[u8]> {
        if self.body_policy == ViewBodyPolicy::Prepared {
            return None;
        }
        self.lines.get(row).map(|l| l.as_slice())
    }

    /// Source-byte column of this row's UTF-8-aligned visible window.
    pub fn line_offset(&self, row: usize) -> u64 {
        if self.body_policy == ViewBodyPolicy::Prepared {
            return 0;
        }
        self.line_offsets.get(row).copied().unwrap_or(0)
    }

    /// Cached absolute byte window, computed during viewport reload. Styling
    /// reads no file bytes and performs no line-index lookup on the input path.
    pub fn line_source(&self, row: usize) -> Option<std::ops::Range<u64>> {
        if self.body_policy == ViewBodyPolicy::Prepared {
            return None;
        }
        self.line_sources.get(row).cloned()
    }

    /// 1-based line number shown in the gutter for `row`.
    pub fn line_number(&self, row: usize) -> u64 {
        self.top + row as u64 + 1
    }

    pub fn set_rows(&mut self, rows: usize) -> Damage {
        self.rows = rows;
        if self.body_policy == ViewBodyPolicy::Prepared {
            return Damage { full: true, ..Damage::default() };
        }
        self.top = self.top.min(self.max_top());
        if let Some(editor) = &mut self.editor {
            editor.set_viewport(self.top, rows);
        }
        self.reload();
        Damage { full: true, ..Damage::default() }
    }

    /// Call when the background index finished: line counts and scrolling
    /// become available.
    pub fn index_ready(&mut self) -> Damage {
        let installing = self.editor.is_none();
        if self.editor.is_none()
            && self.preview.is_none()
            && let (Some(path), Some(file)) = (&self.path, &self.file)
            && file.index().is_some()
        {
            match Document::from_indexed_file(path.clone(), file.clone()) {
                Ok(document) => {
                    let mut editor = Editor::new(document);
                    if self.body_policy == ViewBodyPolicy::LogicalLines {
                        editor.set_viewport(self.top, self.rows);
                    }
                    self.editor = Some(editor);
                }
                Err(error) => {
                    self.notice = error.to_string();
                }
            }
        }
        if self.editor.is_some()
            && let Some((line, column, extend)) = self.pending_goto.take()
            && let Some(editor) = &mut self.editor
        {
            match editor.go_to_line(line, column, extend) {
                Ok(damage) => {
                    if self.body_policy == ViewBodyPolicy::LogicalLines {
                        self.top = editor.top();
                    }
                    self.reload();
                    return damage;
                }
                Err(error) => {
                    self.notice = error.to_string();
                }
            }
        }
        self.reload();
        Damage {
            status: true,
            rows: if installing && self.editor.is_some() && self.rows > 0 { vec![0] } else { Vec::new() },
            ..Damage::default()
        }
    }

    pub fn set_notice(&mut self, notice: String) -> Damage {
        self.notice = notice;
        Damage { status: true, ..Damage::default() }
    }

    fn max_top(&self) -> u64 {
        self.line_count().map_or(0, |n| n.saturating_sub(self.rows as u64))
    }

    /// Scrolls by `delta` lines (clamped). Before the index is ready the
    /// view stays on the first screen.
    pub fn scroll(&mut self, delta: i64) -> Damage {
        // Prepared navigation belongs to the external body owner, including
        // pending pages. Never reinterpret its row delta as logical lines.
        if self.body_policy == ViewBodyPolicy::Prepared {
            return Damage::default();
        }
        let new_top = (self.top as i64 + delta).clamp(0, self.max_top() as i64) as u64;
        let d = new_top as i64 - self.top as i64;
        if d == 0 {
            return Damage::default();
        }
        self.top = new_top;
        if let Some(editor) = &mut self.editor {
            editor.set_viewport(self.top, self.rows);
        }
        if !self.scroll_incremental(d) {
            self.reload();
        }
        let mut damage = Damage { status: true, ..Damage::default() };
        if d.unsigned_abs() as usize >= self.rows {
            damage.full = true;
        } else {
            damage.scroll = d;
            damage.rows =
                if d > 0 { (self.rows - d as usize..self.rows).collect() } else { (0..(-d) as usize).collect() };
        }
        damage
    }

    pub fn scroll_to_end(&mut self) -> Damage {
        self.scroll(i64::MAX / 2)
    }

    pub fn scroll_to_start(&mut self) -> Damage {
        self.scroll(-(self.top as i64))
    }

    fn load_editor_row(
        &self,
        snapshot: &Snapshot,
        abs_line: u64,
    ) -> std::io::Result<(u64, std::ops::Range<u64>, Vec<u8>)> {
        let range = text::line(snapshot, abs_line)?;
        let wanted = range.start.saturating_add(self.first_byte_column).min(range.end);
        let context = wanted.saturating_sub(3).max(range.start);
        let end = wanted.saturating_add(self.line_byte_limit as u64 + 4).min(range.end);
        let bytes = text::read(snapshot, context..end, self.line_byte_limit as u64 + 7)?;
        let start = grid::boundary(&bytes, (wanted - context) as usize);
        let end = grid::boundary(&bytes, (start + self.line_byte_limit).min(bytes.len()));
        Ok((
            context - range.start + start as u64,
            context + start as u64..context + end as u64,
            bytes[start..end].to_vec(),
        ))
    }

    fn record_editor_cache(&mut self, revision: u64, doc_len: u64, line_count: u64) {
        self.cached_valid = true;
        self.cached_top = self.top;
        self.cached_rows = self.rows;
        self.cached_first_byte = self.first_byte_column;
        self.cached_byte_limit = self.line_byte_limit;
        self.cached_doc_len = doc_len;
        self.cached_line_count = line_count;
        self.cached_doc_revision = revision;
    }

    fn scroll_incremental(&mut self, delta: i64) -> bool {
        let shift = delta.unsigned_abs() as usize;
        if shift == 0 || shift >= self.rows || !self.cached_valid || self.preview.is_some() {
            return false;
        }
        let Some(editor) = &self.editor else {
            return false;
        };
        if self.cached_top.checked_add_signed(delta) != Some(self.top)
            || self.cached_rows != self.rows
            || self.cached_first_byte != self.first_byte_column
            || self.cached_byte_limit != self.line_byte_limit
            || self.lines.len() != self.line_offsets.len()
            || self.lines.len() != self.line_sources.len()
        {
            return false;
        }
        let snapshot = editor.document().snapshot();
        let revision = editor.document().revision();
        if snapshot.len() != self.cached_doc_len
            || snapshot.line_count() != self.cached_line_count
            || revision != self.cached_doc_revision
        {
            return false;
        }
        if delta > 0 {
            if self.lines.len() != self.rows {
                return false;
            }
            let exposed = (self.rows - shift..self.rows)
                .take_while(|row| self.top + (*row as u64) < snapshot.line_count())
                .map(|row| self.load_editor_row(&snapshot, self.top + row as u64))
                .collect::<std::io::Result<Vec<_>>>();
            match exposed {
                Ok(loaded) => {
                    self.lines.drain(0..shift);
                    self.line_offsets.drain(0..shift);
                    self.line_sources.drain(0..shift);
                    for (offset, source, bytes) in loaded {
                        self.line_offsets.push(offset);
                        self.line_sources.push(source);
                        self.lines.push(bytes);
                    }
                    self.cached_top = self.top;
                    true
                }
                Err(error) => {
                    self.cached_valid = false;
                    self.notice = error.to_string();
                    true
                }
            }
        } else {
            let exposed = (0..shift)
                .take_while(|row| self.top + (*row as u64) < snapshot.line_count())
                .map(|row| self.load_editor_row(&snapshot, self.top + row as u64))
                .collect::<std::io::Result<Vec<_>>>();
            match exposed {
                Ok(loaded) => {
                    let keep = self.rows - shift;
                    self.lines.truncate(keep);
                    self.line_offsets.truncate(keep);
                    self.line_sources.truncate(keep);
                    let mut new_offsets = Vec::with_capacity(loaded.len());
                    let mut new_sources = Vec::with_capacity(loaded.len());
                    let mut new_lines = Vec::with_capacity(loaded.len());
                    for (offset, source, bytes) in loaded {
                        new_offsets.push(offset);
                        new_sources.push(source);
                        new_lines.push(bytes);
                    }
                    self.line_offsets.splice(0..0, new_offsets);
                    self.line_sources.splice(0..0, new_sources);
                    self.lines.splice(0..0, new_lines);
                    self.cached_top = self.top;
                    true
                }
                Err(error) => {
                    self.cached_valid = false;
                    self.notice = error.to_string();
                    true
                }
            }
        }
    }

    fn refresh_single_row_edit(&mut self, damage: &Damage, old_top: u64) -> bool {
        if self.body_policy != ViewBodyPolicy::LogicalLines
            || damage.full
            || damage.scroll != 0
            || damage.rows.len() != 1
            || old_top != self.top
            || !self.cached_valid
            || self.preview.is_some()
        {
            return false;
        }
        let Some(editor) = &self.editor else {
            return false;
        };
        if self.cached_top != self.top
            || self.cached_rows != self.rows
            || self.cached_first_byte != self.first_byte_column
            || self.cached_byte_limit != self.line_byte_limit
            || self.lines.len() != self.line_offsets.len()
            || self.lines.len() != self.line_sources.len()
        {
            return false;
        }
        let r = damage.rows[0];
        let snapshot = editor.document().snapshot();
        let line_count = snapshot.line_count();
        let expected_visible = (line_count.saturating_sub(self.top) as usize).min(self.rows);
        if line_count != self.cached_line_count || r >= self.lines.len() || self.lines.len() != expected_visible {
            return false;
        }
        let old_r_line_start = self.line_sources[r].start.saturating_sub(self.line_offsets[r]);
        let Ok(new_r_range) = text::line(&snapshot, self.top + r as u64) else {
            return false;
        };
        if new_r_range.start != old_r_line_start {
            return false;
        }
        let doc_delta = snapshot.len() as i128 - self.cached_doc_len as i128;
        if r + 1 < self.lines.len() {
            let old_next_start = self.line_sources[r + 1].start.saturating_sub(self.line_offsets[r + 1]);
            let Ok(new_next_range) = text::line(&snapshot, self.top + (r + 1) as u64) else {
                return false;
            };
            if new_next_range.start as i128 != old_next_start as i128 + doc_delta {
                return false;
            }
        }
        let Ok((offset, source, bytes)) = self.load_editor_row(&snapshot, self.top + r as u64) else {
            return false;
        };
        self.line_offsets[r] = offset;
        self.line_sources[r] = source;
        self.lines[r] = bytes;
        for next_source in &mut self.line_sources[r + 1..] {
            next_source.start = (next_source.start as i128 + doc_delta) as u64;
            next_source.end = (next_source.end as i128 + doc_delta) as u64;
        }
        self.cached_doc_len = snapshot.len();
        self.cached_doc_revision = editor.document().revision();
        true
    }

    fn reload(&mut self) {
        if self.body_policy == ViewBodyPolicy::Prepared {
            self.cached_valid = false;
            return;
        }
        if let Some(editor) = &self.editor {
            self.preview = None;
            let snapshot = editor.document().snapshot();
            let revision = editor.document().revision();
            let result = (0..self.rows)
                .take_while(|row| self.top + (*row as u64) < snapshot.line_count())
                .map(|row| self.load_editor_row(&snapshot, self.top + row as u64))
                .collect::<std::io::Result<Vec<_>>>();
            match result {
                Ok(lines) => {
                    self.line_offsets.clear();
                    self.line_sources.clear();
                    self.lines.clear();
                    for (offset, source, bytes) in lines {
                        self.line_offsets.push(offset);
                        self.line_sources.push(source);
                        self.lines.push(bytes);
                    }
                    self.record_editor_cache(revision, snapshot.len(), snapshot.line_count());
                }
                Err(error) => {
                    self.cached_valid = false;
                    self.notice = error.to_string();
                }
            }
            return;
        }
        self.cached_valid = false;
        self.line_sources.clear();
        if let Some(preview) = &self.preview {
            self.lines.clear();
            self.line_offsets.clear();
            let mut remaining = preview.as_slice();
            for _ in 0..self.rows {
                let end = remaining.iter().position(|b| matches!(b, b'\r' | b'\n')).unwrap_or(remaining.len());
                let line = &remaining[..end];
                let start = grid::boundary(line, self.first_byte_column.min(line.len() as u64) as usize);
                let stop = grid::boundary(line, start.saturating_add(self.line_byte_limit).min(line.len()));
                self.lines.push(line[start..stop].to_vec());
                self.line_offsets.push(start as u64);
                if end == remaining.len() {
                    break;
                }
                let width = if remaining[end..].starts_with(b"\r\n") { 2 } else { 1 };
                remaining = &remaining[end + width..];
            }
            return;
        }
        let Some(file) = &self.file else {
            self.lines = vec![b"No file open. Usage: kwil <file>".to_vec()];
            return;
        };
        let lines = file.lines(self.top, self.rows).and_then(|lines| match lines {
            Some(lines) => Ok(lines),
            None => file.first_lines(self.rows),
        });
        match lines {
            Ok(lines) => {
                let (offsets, lines) = lines
                    .into_iter()
                    .map(|l| {
                        let start = grid::boundary(&l, self.first_byte_column.min(l.len() as u64) as usize);
                        let end = grid::boundary(&l, start.saturating_add(self.line_byte_limit).min(l.len()));
                        (start as u64, l[start..end].to_vec())
                    })
                    .unzip();
                self.line_offsets = offsets;
                self.lines = lines;
            }
            Err(e) => self.notice = e.to_string(),
        }
    }

    pub fn editor(&self) -> Option<&Editor> {
        self.editor.as_ref()
    }
    /// After direct operations call refresh_after_edit with their Damage.
    /// Editing is unavailable until the background sparse index is ready.
    pub fn editor_mut(&mut self) -> Option<&mut Editor> {
        self.editor.as_mut()
    }

    /// Cursor-only damage never changes source bytes. Retain the viewport cache
    /// unless navigation actually moved it; mouse drags must not read every line.
    pub fn refresh_after_cursor(&mut self, damage: Damage) -> Damage {
        if self.body_policy == ViewBodyPolicy::Prepared {
            return damage;
        }
        let top = self.editor.as_ref().map_or(self.top, |editor| editor.top());
        if self.top != top {
            self.top = top;
            self.reload();
        }
        damage
    }

    pub fn refresh_after_edit(&mut self, damage: Damage) -> Damage {
        let old_top = self.top;
        if let Some(editor) = &self.editor {
            if self.body_policy == ViewBodyPolicy::LogicalLines {
                self.top = editor.top();
            }
            self.path = editor.document.path.clone();
            self.file = editor.document.original.clone();
        }
        if (damage.full || damage.scroll != 0 || !damage.rows.is_empty())
            && !self.refresh_single_row_edit(&damage, old_top)
        {
            self.reload();
        }
        damage
    }

    /// Bounded byte window for long-line layout. The frontend chooses a
    /// visible column range; the default never caches an entire giant line.
    pub fn set_horizontal_window(&mut self, first_byte: u64, max_bytes: usize) -> Damage {
        let clamped = max_bytes.clamp(1, 64 << 10);
        let first_changed = self.first_byte_column != first_byte;
        if !first_changed && self.line_byte_limit == clamped {
            return Damage::default();
        }
        let old_first = self.first_byte_column;
        self.first_byte_column = first_byte;
        self.line_byte_limit = clamped;
        if self.body_policy == ViewBodyPolicy::Prepared {
            self.cached_valid = false;
            return Damage { rows: (0..self.rows).collect(), ..Damage::default() };
        }
        if let Some(editor) = &self.editor {
            self.preview = None;
            let snapshot = editor.document().snapshot();
            let revision = editor.document().revision();
            let can_diff = self.cached_valid
                && self.cached_top == self.top
                && self.cached_rows == self.rows
                && self.cached_doc_len == snapshot.len()
                && self.cached_line_count == snapshot.line_count()
                && self.cached_doc_revision == revision
                && self.lines.len() == self.line_offsets.len()
                && self.lines.len() == self.line_sources.len();
            if can_diff {
                let expected_rows = self.rows.min(snapshot.line_count().saturating_sub(self.top) as usize);
                if self.lines.len() == expected_rows {
                    let mut changed = Vec::new();
                    for row in 0..expected_rows {
                        // A line already shorter than the previous origin remains empty
                        // at any origin at or beyond its length.
                        if self.lines[row].is_empty()
                            && self.line_offsets[row] < old_first
                            && first_byte >= self.line_offsets[row]
                        {
                            continue;
                        }
                        match self.load_editor_row(&snapshot, self.top + row as u64) {
                            Ok((offset, source, bytes)) => {
                                if self.line_offsets[row] != offset
                                    || self.line_sources[row] != source
                                    || self.lines[row] != bytes
                                {
                                    self.line_offsets[row] = offset;
                                    self.line_sources[row] = source;
                                    self.lines[row] = bytes;
                                    changed.push(row);
                                }
                            }
                            Err(error) => {
                                self.cached_valid = false;
                                self.notice = error.to_string();
                                return Damage { rows: (0..self.rows).collect(), status: true, ..Damage::default() };
                            }
                        }
                    }
                    self.record_editor_cache(revision, snapshot.len(), snapshot.line_count());
                    return if !changed.is_empty() {
                        Damage { rows: changed, ..Damage::default() }
                    } else if first_changed {
                        // Keep unchanged rows and chrome intact; refresh scrollbar state.
                        Damage { status: true, ..Damage::default() }
                    } else {
                        Damage::default()
                    };
                }
            }
        }
        let old_offsets = std::mem::take(&mut self.line_offsets);
        let old_lines = std::mem::take(&mut self.lines);
        let old_sources = std::mem::take(&mut self.line_sources);
        self.reload();
        let mut changed = Vec::new();
        for row in 0..self.lines.len().max(old_lines.len()) {
            if self.line_offsets.get(row) != old_offsets.get(row)
                || self.lines.get(row) != old_lines.get(row)
                || self.line_sources.get(row) != old_sources.get(row)
            {
                changed.push(row);
            }
        }
        if !changed.is_empty() {
            Damage { rows: changed, ..Damage::default() }
        } else if first_changed {
            Damage { status: true, ..Damage::default() }
        } else {
            Damage::default()
        }
    }

    pub fn execute(&mut self, id: &str, args: &CommandArgs, count: u32) -> std::io::Result<CommandResult> {
        let Some(editor) = &mut self.editor else {
            if id == "navigation.goToLine"
                && let Some(line) = args.line
            {
                self.pending_goto = Some((line, args.column.unwrap_or(1), args.extend));
            }
            return Ok(CommandResult {
                damage: Damage { status: true, ..Damage::default() },
                status: CommandStatus::IndexNotReady,
            });
        };
        let mut result = editor.execute(id, args, count)?;
        result.damage = self.refresh_after_edit(result.damage);
        Ok(result)
    }

    /// Transient notice, exactly as set; frontends must not parse `status_text`.
    pub fn notice(&self) -> &str {
        &self.notice
    }

    /// Zero-based caret coordinates. None when the column is too far into a
    /// long line to be counted here; before editing starts, the first line shown.
    pub fn status_position(&self) -> Option<(u64, u64)> {
        match &self.editor {
            Some(editor) => editor.position_at(editor.primary_cursor().head).ok(),
            None => self.file.as_ref().map(|_| (self.top, 0)),
        }
    }

    /// Background line-index progress while the line count is still unknown.
    pub fn indexing_percent(&self) -> Option<u64> {
        let file = self.file.as_ref()?;
        if self.line_count().is_some() {
            return None;
        }
        let progress = file.progress();
        Some(((u128::from(progress.scanned) * 100) / u128::from(progress.total.max(1))).min(100) as u64)
    }

    pub fn status_text(&self) -> String {
        let mut name = self.path.as_ref().map_or_else(|| "kwil".to_string(), |p| p.display().to_string());
        if self.editor.as_ref().is_some_and(|editor| editor.document().is_dirty()) {
            name.push_str(" *");
        }
        let lines = match (self.file.as_ref(), self.line_count()) {
            (None, _) => String::new(),
            (Some(_), Some(n)) => {
                let (row, column) = self
                    .editor
                    .as_ref()
                    .and_then(|e| e.position_at(e.primary_cursor().head).ok())
                    .unwrap_or((self.top, 0));
                format!("  |  {n} lines  |  Ln {}, Col {}", row + 1, column + 1)
            }
            (Some(f), None) => {
                let p = f.progress();
                format!("  |  ~ indexing {}%", p.scanned * 100 / p.total.max(1))
            }
        };
        let notice = if self.notice.is_empty() { String::new() } else { format!("  |  {}", self.notice) };
        let ending = self.editor.as_ref().map_or("", |e| e.document().line_ending.label());
        let compression = self
            .editor
            .as_ref()
            .and_then(|e| e.document().compression.badge())
            .map_or(String::new(), |badge| format!("{badge}  |  "));
        format!("{compression}{name}{lines}  |  {ending}{notice}")
    }
}

#[cfg(test)]
#[path = "prepared_body_tests.rs"]
mod prepared_body_tests;

#[cfg(test)]
mod viewer_tests {
    use super::*;

    #[test]
    fn decoded_preview_preserves_deferred_navigation_until_prepared_editor() {
        let original = view_with_lines("decoded-preview-goto", 6);
        let mut view = View::from_preview(
            original.path.clone().unwrap(),
            original.file.clone().unwrap(),
            b"preview only".to_vec(),
        );
        view.set_rows(2);
        view.execute(
            "navigation.goToLine",
            &CommandArgs { line: Some(4), column: Some(3), extend: true, ..Default::default() },
            1,
        )
        .unwrap();
        view.index_ready();
        assert_eq!(view.pending_goto, Some((4, 3, true)));
        view.editor = original.editor;
        view.editor.as_mut().unwrap().set_viewport(view.top, view.rows);
        view.index_ready();
        assert!(view.pending_goto.is_none());
        let cursor = view.editor().unwrap().primary_cursor();
        assert_eq!(cursor.anchor, 0);
        assert_eq!(view.editor().unwrap().position_at(cursor.head).unwrap(), (3, 2));
        assert_eq!(view.line((3 - view.top()) as usize), Some(&b"line 3"[..]));
    }

    #[test]
    fn decoded_preview_remains_read_only_and_resize_uses_cached_text() {
        let original = view_with_lines("decoded-preview", 3);
        let path = original.path.clone().unwrap();
        let mut view = View::from_preview(path.clone(), original.file.clone().unwrap(), b"A\r\nB\rC\n\\xD8".to_vec());
        drop(original);
        view.index_ready();
        assert!(view.editor().is_none(), "a ready raw index must not make the preview editable");
        std::fs::remove_file(&path).unwrap();
        view.set_rows(5);
        assert_eq!(view.line(0), Some(&b"A"[..]));
        assert_eq!(view.line(1), Some(&b"B"[..]));
        assert_eq!(view.line(2), Some(&b"C"[..]));
        assert_eq!(view.line(3), Some(&b"\\xD8"[..]));
        assert!(view.line_source(0).is_none(), "presentation escapes have no logical editing coordinates");
        assert!(view.line_count().is_none(), "raw file index must not supply decoded line metrics");
        view.index_ready();
        assert!(view.editor().is_none(), "raw index completion must never attach a UTF-8 editor to encoded bytes");
        assert_eq!(view.line(0), Some(&b"A"[..]));
        let parent = path.parent().unwrap().to_path_buf();
        drop(view);
        std::fs::remove_dir(parent).unwrap();
    }

    fn view_with_lines(name: &str, n: usize) -> View {
        // One file per test: tests run in parallel and must not share it.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kwil-vm-test-{}-{id}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt");
        let text: String = (0..n).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let file = TextFile::open(&path).unwrap();
        file.build_index(2).unwrap();
        let mut v = View::new(Some((path, file)));
        v.set_rows(10);
        v
    }

    #[test]
    fn index_completion_damages_newly_available_caret() {
        let mut view = view_with_lines("late-caret", 10);
        // The frontend has drawn the viewer while the index worker ran.
        view.editor = None;
        let damage = view.index_ready();
        assert!(view.editor().is_some());
        assert!(damage.full || damage.rows.contains(&0));
        assert!(damage.status);
    }

    #[test]
    fn scroll_reports_copy_and_exposed_rows() {
        let mut v = view_with_lines("scroll", 100);
        let d = v.scroll(3);
        assert_eq!(d.scroll, 3);
        assert_eq!(d.rows, vec![7, 8, 9]);
        assert!(!d.full);
        assert_eq!(v.line(0), Some(&b"line 3"[..]));
        let d = v.scroll(-2);
        assert_eq!((d.scroll, d.rows), (-2, vec![0, 1]));
        assert_eq!(v.line(0), Some(&b"line 1"[..]));
    }

    #[test]
    fn scroll_clamps_and_jumps_redraw_fully() {
        let mut v = view_with_lines("clamp", 100);
        // 100 lines + the empty line after the last newline = 101.
        let d = v.scroll_to_end();
        assert!(d.full);
        assert_eq!(v.top(), 91);
        assert_eq!(v.scroll(5), Damage::default());
        v.scroll_to_start();
        assert_eq!(v.top(), 0);
    }

    #[test]
    fn incremental_scroll_and_single_row_edit_match_full_reload() {
        let mut v = view_with_lines("incremental", 40);
        v.set_horizontal_window(2, 64 << 10);
        let mut expected = view_with_lines("incremental-ref", 40);
        expected.set_horizontal_window(2, 64 << 10);

        for delta in [3i64, 4, -2, -3, 1, 20, -5] {
            v.scroll(delta);
            expected.scroll(delta);
            expected.reload();
            assert_eq!(v.lines, expected.lines);
            assert_eq!(v.line_offsets, expected.line_offsets);
            assert_eq!(v.line_sources, expected.line_sources);
        }

        // Single-row edit near top of viewport updates that row and shifts subsequent sources.
        v.scroll_to_start();
        let target_offset = v.line_sources[2].start;
        let cursor_damage = v.editor_mut().unwrap().set_cursors(vec![Cursor::caret(target_offset)], 0).unwrap();
        v.refresh_after_cursor(cursor_damage);
        v.execute("edit.insert", &CommandArgs { text: Some("XYZ".into()), ..Default::default() }, 1).unwrap();

        expected.scroll_to_start();
        expected.editor_mut().unwrap().set_cursors(vec![Cursor::caret(target_offset)], 0).unwrap();
        expected.execute("edit.insert", &CommandArgs { text: Some("XYZ".into()), ..Default::default() }, 1).unwrap();
        expected.reload();

        assert_eq!(v.lines, expected.lines);
        assert_eq!(v.line_offsets, expected.line_offsets);
        assert_eq!(v.line_sources, expected.line_sources);

        // Multi-line edit falls back cleanly and stays identical to full reload.
        v.execute("edit.insert", &CommandArgs { text: Some("A\nB".into()), ..Default::default() }, 1).unwrap();
        expected.execute("edit.insert", &CommandArgs { text: Some("A\nB".into()), ..Default::default() }, 1).unwrap();
        expected.reload();
        assert_eq!(v.lines, expected.lines);
        assert_eq!(v.line_offsets, expected.line_offsets);
        assert_eq!(v.line_sources, expected.line_sources);
    }

    #[test]
    fn horizontal_window_damages_only_changed_rows_and_skips_noops() {
        let content = format!("{}\nshort\n{}\n", "a".repeat(40), "b".repeat(40));
        let mut v = View::new(None);
        v.set_rows(4);
        v.execute("edit.insert", &CommandArgs { text: Some(content), ..Default::default() }, 1).unwrap();

        assert_eq!(v.set_horizontal_window(0, 16 << 10), Damage::default());

        let d = v.set_horizontal_window(10, 16 << 10);
        assert!(!d.full, "horizontal scroll must not force full frame damage");
        assert_eq!(d.scroll, 0);
        assert_eq!(d.rows, vec![0, 1, 2]);
        assert_eq!(v.line(0), Some(&b"a".repeat(30)[..]));
        assert_eq!(v.line(1), Some(&b""[..]));
        assert_eq!(v.line(2), Some(&b"b".repeat(30)[..]));

        // Moving further past the short line must not mark row 1 dirty.
        let d2 = v.set_horizontal_window(20, 16 << 10);
        assert!(!d2.full);
        assert_eq!(d2.rows, vec![0, 2]);

        // Moving past every visible line preserves rows and only nudges status/scrollbars.
        let d3 = v.set_horizontal_window(100, 16 << 10);
        assert!(!d3.full);
        assert_eq!(d3.rows, vec![0, 2]);
        let d4 = v.set_horizontal_window(200, 16 << 10);
        assert!(!d4.full);
        assert!(d4.rows.is_empty());
        assert!(d4.status);

        // Unchanged call is a complete no-op.
        assert_eq!(v.set_horizontal_window(200, 16 << 10), Damage::default());
    }
}

pub mod file_type_registration;
pub mod folder_list;

#[cfg(test)]
mod cursor_cache_tests {
    use super::*;
    #[test]
    fn cursor_drag_reuses_visible_text_until_the_viewport_moves() {
        let mut view = View::new(None);
        view.set_rows(8);
        view.execute("edit.insert", &CommandArgs { text: Some("one line\n".repeat(64)), ..Default::default() }, 1)
            .unwrap();
        let damage = view.editor_mut().unwrap().set_cursors(vec![Cursor::caret(0)], 0).unwrap();
        view.refresh_after_cursor(damage);
        view.lines[0].reserve(4096);
        let capacity = view.lines[0].capacity();
        let before = view.lines.clone();
        let damage = view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![Cursor { anchor: 0, head: 20, desired_column: None }], 0)
            .unwrap();
        assert!(!damage.rows.is_empty());
        view.refresh_after_cursor(damage);
        assert_eq!(view.lines, before);
        assert_eq!(
            view.lines[0].capacity(),
            capacity,
            "drag must retain the existing byte cache, not read/allocate it again"
        );
        let damage = view.editor_mut().unwrap().set_cursors(vec![Cursor::caret(100)], 0).unwrap();
        view.refresh_after_cursor(damage);
        assert!(view.top() > 0);
        assert_eq!(view.line(0), Some(&b"one line"[..]));
    }
}

pub mod log_follow;
pub mod log_session;
pub mod log_view;

pub mod compare_source;
pub mod late_keys;
pub mod snapshot_layout_source;
