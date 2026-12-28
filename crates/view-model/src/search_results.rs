//! Folder search results for display: matching lines grouped by file in one
//! bounded list. The worker's spool keeps the complete stream and the count
//! keeps running; this holds only what a person can scroll through, so a broad
//! query over a large tree cannot fill the memory.
use crate::{
    palette_session::display_text,
    search_session::{ResultText, counted},
};
use kwil_core_search::{FileEvent, FileHit, worker::SearchKey};
use std::{collections::HashMap, ops::Range, path::Path, sync::Arc};

/// Matching lines (and unreadable files) the list keeps.
pub const MAX_RESULTS: usize = kwil_core_search::ORDERED_RESULTS;
/// Highlighted matches per line.
const MAX_RANGES: usize = 16;

/// Stable while one query streams: files and lines are only appended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultRow {
    File(usize),
    Line { file: usize, line: usize },
}

pub struct ResultLine {
    pub number: u64,
    /// First match in original file bytes, the range an open action carries.
    first_match: Range<u64>,
    text: Vec<u8>,
    whole: bool,
    ranges: Vec<Range<usize>>,
    /// The line has text before the preview.
    cut: bool,
}

impl ResultLine {
    fn new(hit: FileHit) -> Self {
        let first = hit.match_ranges.first().cloned().unwrap_or(0..0);
        Self {
            number: hit.line_number,
            first_match: hit.line_offset + first.start as u64..hit.line_offset + first.end as u64,
            ranges: hit.preview_ranges(MAX_RANGES),
            cut: hit.preview_offset != 0,
            whole: !hit.line_truncated,
            text: hit.line,
        }
    }
    /// What the line said when it was found.
    pub(crate) fn found(&self) -> Option<ResultText> {
        ResultText::new(&self.text, self.whole)
    }

    /// At most `columns` characters around the first match, as display text
    /// that alternates between plain (false) and matched (true) pieces.
    pub fn pieces(&self, columns: usize) -> Vec<(String, bool)> {
        let blank = self.text.iter().take_while(|byte| byte.is_ascii_whitespace()).count();
        let first = self.ranges.first().map_or(blank, |range| range.start);
        let mut start = blank.min(first);
        let mut left = columns;
        let mut pieces = Vec::new();
        // A match far to the right is brought into view with some text before it.
        let before = String::from_utf8_lossy(&self.text[start..first]).chars().count();
        if before > columns * 2 / 3 {
            let skip = before - columns / 4;
            while (start < first && !is_boundary(self.text[start]))
                || String::from_utf8_lossy(&self.text[start..first]).chars().count() > before - skip
            {
                start += 1;
            }
        }
        if self.cut || before > columns * 2 / 3 {
            pieces.push(("…".into(), false));
            left = left.saturating_sub(1);
        }
        let mut push = |bytes: &[u8], matched: bool| {
            let text: String = String::from_utf8_lossy(bytes).replace('\t', " ").chars().take(left).collect();
            left -= text.chars().count();
            if !text.is_empty() {
                pieces.push((display_text(&text), matched));
            }
        };
        for range in &self.ranges {
            if range.start >= start {
                push(&self.text[start..range.start], false);
                push(&self.text[range.clone()], true);
                start = range.end;
            }
        }
        push(&self.text[start..], false);
        pieces
    }
}

fn is_boundary(byte: u8) -> bool {
    byte & 0xc0 != 0x80
}

pub struct ResultFile {
    pub path: Arc<Path>,
    pub lines: Vec<ResultLine>,
    /// The file could not be read to its end.
    pub error: Option<String>,
    pub collapsed: bool,
}

impl ResultFile {
    fn rows(&self) -> usize {
        1 + if self.collapsed { 0 } else { self.lines.len() }
    }
}

#[derive(Default)]
pub struct ResultTree {
    key: Option<SearchKey>,
    files: Vec<ResultFile>,
    by_path: HashMap<Arc<Path>, usize>,
    kept: usize,
    truncated: bool,
    selected: Option<ResultRow>,
    /// The user moved or folded something: the order must not change any more.
    touched: bool,
    /// The rows were put into their final order.
    sorted: bool,
}

impl ResultTree {
    pub fn key(&self) -> Option<SearchKey> {
        self.key
    }
    pub fn files(&self) -> &[ResultFile] {
        &self.files
    }
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
    /// More results exist than the list keeps.
    pub fn truncated(&self) -> bool {
        self.truncated
    }
    pub fn matching_files(&self) -> u64 {
        self.files.iter().filter(|file| !file.lines.is_empty()).count() as u64
    }
    pub fn selected(&self) -> Option<ResultRow> {
        self.selected
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    /// The first event of a query replaces the previous query's results, so a
    /// keystroke does not blank the list before there is something to show.
    pub(crate) fn begin(&mut self, key: SearchKey) {
        if self.key != Some(key) {
            self.clear();
            self.key = Some(key);
        }
    }
    pub(crate) fn extend(&mut self, rows: Vec<FileEvent>) {
        for row in rows {
            if self.kept == MAX_RESULTS {
                self.truncated = true;
                return;
            }
            self.kept += 1;
            match row {
                FileEvent::Hit(hit) => {
                    let file = self.file(&hit.path);
                    file.lines.push(ResultLine::new(hit));
                }
                FileEvent::Error { path, message } => self.file(&path).error = Some(message),
            }
        }
    }
    /// Rows painted before the final order may show other files.
    pub fn is_sorted(&self) -> bool {
        self.sorted
    }
    /// Parallel workers finish files in any order. Put the complete list into
    /// the order the search worker sorted, unless the user already works with it.
    pub(crate) fn finish(&mut self, order: &[u32]) {
        if self.touched || self.sorted || order.len() != self.files.len() {
            return;
        }
        let mut files: Vec<_> = std::mem::take(&mut self.files).into_iter().map(Some).collect();
        self.files = order.iter().filter_map(|index| files.get_mut(*index as usize)?.take()).collect();
        // Never lose a file, whatever the order says.
        self.files.extend(files.into_iter().flatten());
        self.by_path.clear();
        self.sorted = true;
    }
    fn file(&mut self, path: &Path) -> &mut ResultFile {
        let index = match self.by_path.get(path) {
            Some(index) => *index,
            None => {
                let path: Arc<Path> = path.into();
                self.by_path.insert(path.clone(), self.files.len());
                self.files.push(ResultFile { path, lines: Vec::new(), error: None, collapsed: false });
                self.files.len() - 1
            }
        };
        &mut self.files[index]
    }

    pub fn row_count(&self) -> usize {
        self.files.iter().map(ResultFile::rows).sum()
    }
    /// The rows of one window. Frontends lay out only these.
    pub fn rows(&self, first: usize, count: usize) -> Vec<ResultRow> {
        let mut rows = Vec::with_capacity(count.min(MAX_RESULTS));
        let mut top = 0;
        for (index, file) in self.files.iter().enumerate() {
            let end = top + file.rows();
            for at in first.max(top)..end.min(first.saturating_add(count)) {
                rows.push(match at - top {
                    0 => ResultRow::File(index),
                    line => ResultRow::Line { file: index, line: line - 1 },
                });
            }
            top = end;
            if top >= first.saturating_add(count) {
                break;
            }
        }
        rows
    }
    /// Position of a row in the list; a line of a folded file is at its header.
    pub fn index_of(&self, row: ResultRow) -> usize {
        let (file, line) = match row {
            ResultRow::File(file) => (file, 0),
            ResultRow::Line { file, line } => (file, line + 1),
        };
        let top: usize = self.files.iter().take(file).map(ResultFile::rows).sum();
        top + if self.files.get(file).is_none_or(|file| file.collapsed) { 0 } else { line }
    }
    /// False for a row the list does not have (any more).
    pub(crate) fn select(&mut self, row: ResultRow) -> bool {
        let exists = match row {
            ResultRow::File(file) => file < self.files.len(),
            ResultRow::Line { file, line } => self.files.get(file).is_some_and(|file| line < file.lines.len()),
        };
        if exists {
            self.touched = true;
            self.selected = Some(row);
        }
        exists
    }
    /// Move the selection by `delta` visible rows; the first move picks a line.
    pub(crate) fn step(&mut self, delta: isize) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let at = match self.selected {
            Some(row) => self.index_of(row).saturating_add_signed(delta).min(count - 1),
            None => usize::from(self.files[0].rows() > 1),
        };
        if let Some(row) = self.rows(at, 1).first() {
            self.select(*row);
        }
    }
    pub(crate) fn toggle(&mut self, file: usize) {
        if let Some(collapsed) = self.files.get(file).map(|file| file.collapsed) {
            self.fold(file, !collapsed);
        }
    }
    /// Left and Right in the list: fold the selected file, or step out to its
    /// header when a line is selected.
    pub(crate) fn fold_selected(&mut self, collapsed: bool) {
        match self.selected {
            Some(ResultRow::Line { file, .. }) if collapsed => {
                self.select(ResultRow::File(file));
            }
            Some(ResultRow::File(file)) => self.fold(file, collapsed),
            _ => {}
        }
    }
    fn fold(&mut self, file: usize, collapsed: bool) {
        self.touched = true;
        self.files[file].collapsed = collapsed;
        if collapsed && matches!(self.selected, Some(ResultRow::Line { file: at, .. }) if at == file) {
            self.selected = Some(ResultRow::File(file));
        }
    }
    /// The next or previous matching line, across files and around the ends.
    /// Unfolds the file it lands in.
    pub(crate) fn step_line(&mut self, forward: bool) -> Option<ResultRow> {
        let files = self.files.len();
        let (file, line) = match self.selected {
            Some(ResultRow::Line { file, line }) => (file, Some(line)),
            Some(ResultRow::File(file)) => (file, None),
            None => (if forward { 0 } else { files.checked_sub(1)? }, None),
        };
        let inside = match line {
            Some(line) if forward => (line + 1 < self.files[file].lines.len()).then_some(line + 1),
            Some(line) => line.checked_sub(1),
            None if forward || self.selected.is_none() => {
                let lines = self.files.get(file)?.lines.len();
                lines.checked_sub(1).map(|last| if forward { 0 } else { last })
            }
            None => None,
        };
        let row = match inside {
            Some(line) => ResultRow::Line { file, line },
            None => (1..=files)
                .map(|step| if forward { (file + step) % files } else { (file + files - step) % files })
                .find(|file| !self.files[*file].lines.is_empty())
                .map(|file| ResultRow::Line {
                    file,
                    line: if forward { 0 } else { self.files[file].lines.len() - 1 },
                })?,
        };
        let ResultRow::Line { file, .. } = row else { return None };
        self.files[file].collapsed = false;
        self.select(row);
        Some(row)
    }
    /// A row in words, for assistive technology.
    pub fn describe<'a>(&'a self, row: ResultRow, relative: impl Fn(&'a Path) -> &'a Path) -> Option<String> {
        const COLUMNS: usize = 160;
        match row {
            ResultRow::File(file) => {
                let file = self.files.get(file)?;
                let path = display_text(&relative(&file.path).to_string_lossy());
                Some(match &file.error {
                    Some(error) => format!("{path}: {error}"),
                    None => format!("{path}, {}", counted(file.lines.len() as u64, "result", "results")),
                })
            }
            ResultRow::Line { file, line } => {
                let line = self.files.get(file)?.lines.get(line)?;
                let text: String = line.pieces(COLUMNS).into_iter().map(|(text, _)| text).collect();
                Some(format!("Line {}: {text}", line.number))
            }
        }
    }
    /// Native path, first match in original bytes and line number of a line.
    pub fn target(&self, row: ResultRow) -> Option<(&Path, Range<u64>, u64)> {
        let ResultRow::Line { file, line } = row else { return None };
        let file = self.files.get(file)?;
        let line = file.lines.get(line)?;
        Some((&file.path, line.first_match.clone(), line.number))
    }
    pub(crate) fn found(&self, row: ResultRow) -> Option<ResultText> {
        let ResultRow::Line { file, line } = row else { return None };
        self.files.get(file)?.lines.get(line)?.found()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const KEY: SearchKey = SearchKey { document_id: 0, revision: 0, generation: 1 };

    fn hit(path: &str, line_number: u64) -> FileEvent {
        FileEvent::Hit(FileHit {
            path: PathBuf::from(path),
            line_number,
            line_offset: line_number * 10,
            line: b"a needle".to_vec(),
            preview_offset: 0,
            line_truncated: false,
            match_ranges: std::iter::once(2..8).collect(),
            ranges_truncated: false,
            utf16: false,
        })
    }
    fn tree(rows: Vec<FileEvent>) -> ResultTree {
        let mut tree = ResultTree::default();
        tree.begin(KEY);
        tree.extend(rows);
        tree
    }
    fn line(file: usize, line: usize) -> ResultRow {
        ResultRow::Line { file, line }
    }

    #[test]
    fn interleaved_files_group_and_sort_until_the_user_works_with_the_list() {
        let mut list = tree(vec![hit("b", 1), hit("a", 1), hit("b", 2)]);
        let shape = |list: &ResultTree| {
            list.files().iter().map(|f| (f.path.display().to_string(), f.lines.len())).collect::<Vec<_>>()
        };
        assert_eq!(shape(&list), [("b".into(), 2), ("a".into(), 1)], "rows of one file stay together");
        assert_eq!(list.matching_files(), 2);
        assert!(!list.is_sorted());
        list.finish(&[1, 0]);
        assert_eq!(shape(&list), [("a".into(), 1), ("b".into(), 2)], "an untouched complete list is sorted");
        assert!(list.is_sorted(), "rows painted before are recognised as old");
        let mut broken = tree(vec![hit("b", 1), hit("a", 1)]);
        broken.finish(&[1, 1]);
        assert_eq!(shape(&broken).len(), 2, "an impossible order loses no file");
        let mut used = tree(vec![hit("b", 1), hit("a", 1)]);
        used.step(1);
        used.finish(&[1, 0]);
        assert_eq!(used.selected(), Some(line(0, 0)));
        assert_eq!(&*used.files()[0].path, Path::new("b"), "rows never move under the user's selection");
    }

    #[test]
    fn windows_contain_only_the_asked_rows_and_skip_folded_lines() {
        let mut list = tree((0..5000).map(|n| hit(if n < 3000 { "a" } else { "b" }, n + 1)).collect());
        assert_eq!(list.row_count(), 5002);
        assert_eq!(list.rows(2999, 4), [line(0, 2998), line(0, 2999), ResultRow::File(1), line(1, 0)]);
        assert_eq!(list.rows(5001, 10), [line(1, 1999)], "the end of the list is short");
        assert!(list.rows(6000, 10).is_empty());
        list.select(line(0, 40));
        list.toggle(0);
        assert_eq!(list.row_count(), 2002);
        assert_eq!(list.selected(), Some(ResultRow::File(0)), "folding never hides the selection");
        assert_eq!(list.rows(0, 3), [ResultRow::File(0), ResultRow::File(1), line(1, 0)]);
        for row in list.rows(0, 50) {
            assert_eq!(list.rows(list.index_of(row), 1), [row]);
        }
    }

    #[test]
    fn stepping_through_lines_crosses_files_unfolds_and_wraps() {
        let mut list = tree(vec![hit("a", 1), hit("a", 2), hit("b", 7)]);
        list.extend(vec![FileEvent::Error { path: "locked".into(), message: "denied".into() }]);
        list.toggle(1);
        assert_eq!(list.step_line(true), Some(line(0, 0)));
        assert_eq!(list.step_line(true), Some(line(0, 1)));
        assert_eq!(list.step_line(true), Some(line(1, 0)));
        assert!(!list.files()[1].collapsed, "the result jumped to is visible");
        assert_eq!(list.step_line(true), Some(line(0, 0)), "files without lines are skipped");
        assert_eq!(list.step_line(false), Some(line(1, 0)));
        assert_eq!(list.step_line(false), Some(line(0, 1)));
        list.select(ResultRow::File(1));
        assert_eq!(list.step_line(false), Some(line(0, 1)), "back from a header is the line above it");
        assert_eq!(tree(Vec::new()).step_line(true), None);
        assert_eq!(tree(Vec::new()).step_line(false), None);
    }

    #[test]
    fn the_list_is_bounded_and_says_so() {
        let rows = MAX_RESULTS as u64 + 5;
        let list = tree((0..rows).map(|n| hit("a", n + 1)).collect());
        assert_eq!(list.files()[0].lines.len(), MAX_RESULTS);
        assert!(list.truncated());
    }

    #[test]
    fn a_new_query_replaces_the_list_only_when_it_answers() {
        let mut list = tree(vec![hit("a", 1)]);
        list.begin(KEY);
        assert_eq!(list.row_count(), 2, "further pages of the same query append");
        list.begin(SearchKey { generation: 2, ..KEY });
        assert!(list.is_empty());
    }

    #[test]
    fn pieces_highlight_the_match_and_bring_a_far_one_into_view() {
        let show = |text: &str, range: Range<usize>, columns| {
            let mut event = hit("a", 1);
            let FileEvent::Hit(hit) = &mut event else { unreachable!() };
            hit.line = text.as_bytes().to_vec();
            hit.match_ranges = std::iter::once(range).collect();
            tree(vec![event]).files[0].lines[0].pieces(columns)
        };
        let piece = |text: &str, matched| (text.to_owned(), matched);
        assert_eq!(show("  \tlet x = 1;", 7..8, 40), [piece("let ", false), piece("x", true), piece(" = 1;", false)]);
        let far = format!("{}needle", "é".repeat(100));
        let shown = show(&far, 200..206, 40);
        assert_eq!(shown[0].0, "…");
        assert_eq!(shown[1], piece(&"é".repeat(10), false), "text is cut at a character boundary");
        assert_eq!(shown[2], piece("needle", true));
        assert_eq!(show("needle", 0..6, 3), [piece("nee", true)], "never longer than the row");
        // A preview from the middle of a long line says so.
        let mut event = hit("a", 1);
        let FileEvent::Hit(hit) = &mut event else { unreachable!() };
        (hit.preview_offset, hit.match_ranges) = (900, std::iter::once(902..908).collect());
        let list = tree(vec![event]);
        assert_eq!(list.files[0].lines[0].pieces(40), [piece("…", false), piece("a ", false), piece("needle", true)]);
        assert_eq!(list.target(line(0, 0)).unwrap().1, 912..918, "the target is still the place in the file");
    }
}
