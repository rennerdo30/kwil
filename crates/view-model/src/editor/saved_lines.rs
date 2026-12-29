//! Lines changed since the last save, kept as one bounded list of line runs.
//! Every edit folds its own runs into the list, so the cost follows the edits
//! and never the file. No text is compared and no file-sized pass exists.
use super::*;

/// More separate changed places than this are joined with their neighbours, so
/// a replace-all with millions of matches stays small. Unchanged lines between
/// two joined places are then marked too; no changed line ever loses its mark.
const MAX_RUNS: usize = 16 << 10;
/// Runs kept in all for undoing edits that joined several changed places.
const MAX_KEPT_RUNS: usize = 4 * MAX_RUNS;

/// The lines `old` of an earlier text became the lines `new` of a later one.
/// An empty `new` means lines were deleted before the line `new.start`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineRun {
    pub old: Range<u64>,
    pub new: Range<u64>,
    /// Distance from the saved text of the first history step that made it.
    step: u64,
}
impl LineRun {
    pub fn is_deletion(&self) -> bool {
        self.new.is_empty()
    }
    /// Lines gained from the start of the text up to the end of this run.
    fn gained(&self) -> i64 {
        self.new.end as i64 - self.old.end as i64
    }
    /// Lines gained by this run alone.
    fn own(&self) -> i64 {
        length(&self.new) - length(&self.old)
    }
}
fn length(lines: &Range<u64>) -> i64 {
    lines.end.saturating_sub(lines.start) as i64
}

/// What the gutter shows beside one line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineChange {
    pub changed: bool,
    pub deleted_above: bool,
    pub deleted_below: bool,
}

/// Ranges share a line, or an empty one lies strictly inside the other.
fn touches(a: &Range<u64>, b: &Range<u64>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => a.start == b.start,
        (true, false) => b.start < a.start && a.start < b.end,
        (false, true) => a.start < b.start && b.start < a.end,
        (false, false) => a.start < b.end && b.start < a.end,
    }
}
fn before(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.end <= b.start && !touches(a, b)
}
fn moved(line: u64, by: i64) -> u64 {
    line.saturating_add_signed(by)
}

fn push(runs: &mut Vec<LineRun>, run: LineRun) {
    if run.old.is_empty() && run.new.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.step == run.step
        && last.is_deletion() == run.is_deletion()
        && last.new.end == run.new.start
        && last.old.end == run.old.start
    {
        last.old.end = run.old.end;
        last.new.end = run.new.end;
        return;
    }
    runs.push(run);
}

/// Join close neighbours in pairs until the list is short enough again.
fn join_close<T>(runs: &mut Vec<T>, between: impl Fn(&T, &T) -> u64, join: impl Fn(&mut T, &T)) {
    let mut gap = 1_u64;
    while runs.len() > MAX_RUNS {
        gap = gap.saturating_mul(2);
        let mut joined = false;
        runs.dedup_by(|run, last| {
            joined = !joined && between(last, run) < gap;
            if joined {
                join(last, run);
            }
            joined
        });
    }
}
fn limit(runs: &mut Vec<LineRun>) {
    join_close(
        runs,
        |last, run| run.new.start.saturating_sub(last.new.end),
        |last, run| {
            last.old.end = run.old.end;
            last.new.end = run.new.end;
            last.step = last.step.min(run.step);
        },
    );
}

/// Fold `edits` (ascending, in the coordinates `runs` ends at) into `runs`.
/// Taking `back` a step puts deleted lines into its own gap, not into the
/// gap of an older deletion at the same place.
fn fold(runs: &mut Vec<LineRun>, edits: &[LineRun], step: u64, back: bool) {
    let Some(first) = edits.first() else { return };
    let other_gap = |run: &LineRun, at: &Range<u64>| back && run.is_deletion() && at.is_empty() && run.step != step;
    let kept = runs.partition_point(|run| before(&run.new, &first.old));
    let mut rest = runs.split_off(kept).into_iter().peekable();
    let mut edits = edits.iter().peekable();
    // Lines gained between the oldest text and the one the edits apply to,
    // and lines gained by the edits themselves, both up to this position.
    let mut gained = runs.last().map_or(0, LineRun::gained);
    let mut shift = 0;
    while let Some(edit) = edits.next() {
        while let Some(run) =
            rest.next_if(|run| before(&run.new, &edit.old) || touches(&run.new, &edit.old) && other_gap(run, &edit.old))
        {
            gained = run.gained();
            push(runs, LineRun { new: moved(run.new.start, shift)..moved(run.new.end, shift), ..run });
        }
        let mut middle = edit.old.clone();
        let mut old_start = moved(middle.start, -gained);
        let mut lines = edit.own();
        let mut first_step = step;
        loop {
            if let Some(run) = rest.next_if(|run| touches(&run.new, &middle) && !other_gap(run, &middle)) {
                middle = middle.start.min(run.new.start)..middle.end.max(run.new.end);
                old_start = old_start.min(run.old.start);
                gained = run.gained();
                first_step = first_step.min(run.step);
            } else if let Some(next) = edits.next_if(|next| touches(&next.old, &middle)) {
                middle.end = middle.end.max(next.old.end);
                lines += next.own();
            } else {
                break;
            }
        }
        let run = LineRun {
            old: old_start..moved(middle.end, -gained),
            new: moved(middle.start, shift)..moved(middle.end, shift + lines),
            step: first_step,
        };
        shift += lines;
        push(runs, run);
    }
    for run in rest {
        push(runs, LineRun { new: moved(run.new.start, shift)..moved(run.new.end, shift), ..run });
    }
    limit(runs);
}

/// Whether folding loses where one of `runs` started or ended.
fn joins(runs: &[LineRun], edits: &[LineRun]) -> bool {
    runs.len() + edits.len() > MAX_RUNS
        || edits.iter().any(|edit| {
            let from = runs.partition_point(|run| before(&run.new, &edit.old));
            runs.get(from).is_some_and(|run| {
                touches(&run.new, &edit.old) && (edit.old.start < run.new.start || run.new.end < edit.old.end)
            })
        })
}

fn inverse(runs: &[LineRun]) -> Vec<LineRun> {
    runs.iter().map(|run| LineRun { old: run.new.clone(), new: run.old.clone(), step: 0 }).collect()
}

/// The runs of one model edit, collected while it is applied: from the last
/// edit to the first, the replaced lines and the number of lines gained.
#[derive(Clone, Debug, Default)]
pub(super) struct EditLines(Vec<(Range<u64>, i64)>);
impl EditLines {
    /// Edits arrive in descending order and in the coordinates of `before`.
    /// `rows` are the lines of both range ends.
    pub fn prepend(&mut self, before: &Snapshot, edit: &Edit, rows: (u64, u64), gained: i64) -> io::Result<()> {
        let (first, last) = (edit.insert.edge(false)?, edit.insert.edge(true)?);
        self.add(replaced_lines(before, &edit.range, rows, first, last, gained)?, gained);
        Ok(())
    }
    fn add(&mut self, old: Range<u64>, gained: i64) {
        let deletion = |old: &Range<u64>, gained: i64| length(old) + gained == 0;
        if let Some((last, more)) = self.0.last_mut()
            && (old.end > last.start || old.end == last.start && deletion(&old, gained) == deletion(last, *more))
        {
            // Several edits in one line, or in lines next to each other.
            *last = old.start..old.end.max(last.end);
            *more += gained;
            return;
        }
        self.0.push((old, gained));
        if self.0.len() > 2 * MAX_RUNS {
            self.join_close();
        }
    }
    fn join_close(&mut self) {
        join_close(
            &mut self.0,
            |(last, _), (run, _)| last.start.saturating_sub(run.end),
            |(last, gained), (run, more)| {
                last.start = run.start;
                *gained += more;
            },
        );
    }
    pub fn finish(mut self) -> Vec<LineRun> {
        self.join_close();
        let mut shift = 0;
        let run = |(old, gained): (Range<u64>, i64)| {
            let start = moved(old.start, shift);
            shift += gained;
            LineRun { new: start..moved(old.end, shift).max(start), old, step: 0 }
        };
        self.0.into_iter().rev().map(run).collect()
    }
    /// A compound edit knows only its net shapes and the text after it.
    pub fn compound(before: &Snapshot, after: &Snapshot, shapes: &[receipts::Shape]) -> io::Result<Vec<LineRun>> {
        let mut shift = after.len() as i128 - before.len() as i128;
        let mut lines = Self::default();
        for shape in shapes.iter().rev() {
            shift -= shape.inserted as i128 - (shape.range.end - shape.range.start) as i128;
            let at = (shape.range.start as i128 + shift) as u64;
            let rows = (text::row(before, shape.range.start)?, text::row(before, shape.range.end)?);
            let inserted = text::row(after, at + shape.inserted)? - text::row(after, at)?;
            let gained = inserted as i64 - (rows.1 - rows.0) as i64;
            let edge = |at| if shape.inserted == 0 { Ok(None) } else { text::byte(after, at) };
            let (first, last) = (edge(at)?, edge((at + shape.inserted).saturating_sub(1))?);
            lines.add(replaced_lines(before, &shape.range, rows, first, last, gained)?, gained);
        }
        Ok(lines.finish())
    }
    /// One run for an edit whose single places are not known here.
    pub fn whole(old: Range<u64>, new: Range<u64>) -> Vec<LineRun> {
        vec![LineRun { old, new, step: 0 }]
    }
    /// History keeps a typing burst as one step, so its lines are one list.
    pub fn append(runs: &mut Vec<LineRun>, next: &[LineRun]) {
        fold(runs, next, 0, false);
    }
}

/// The lines whose text an edit touches. Whole lines added or removed at a line
/// boundary leave their neighbours alone, so Enter at the end of a line marks
/// the new line only. `first` and `last` are the outer inserted bytes.
fn replaced_lines(
    before: &Snapshot,
    range: &Range<u64>,
    rows: (u64, u64),
    first: Option<u8>,
    last: Option<u8>,
    gained: i64,
) -> io::Result<Range<u64>> {
    let is_break = |byte: Option<u8>| matches!(byte, Some(b'\r' | b'\n'));
    let line_end = |at| text::byte(before, at).map(|byte| byte.is_none() || is_break(byte));
    let line_start = |at: u64| -> io::Result<bool> {
        if at == 0 {
            return Ok(true);
        }
        let previous = text::byte(before, at - 1)?;
        Ok(previous == Some(b'\n') || previous == Some(b'\r') && text::byte(before, at)? != Some(b'\n'))
    };
    let mut end = rows.1 + 1;
    if (is_break(last) || last.is_none() && line_start(range.start)?) && line_start(range.end)? {
        end -= 1;
    }
    if (is_break(first) || first.is_none() && line_end(range.end)?) && line_end(range.start)? {
        let lines = rows.0 + 1..end;
        if lines.start <= lines.end && length(&lines) + gained >= 0 {
            return Ok(lines);
        }
    }
    Ok(rows.0..end)
}

/// Changes from the saved text to the current one, plus the position in the
/// linear history relative to the saved text. A run that only exists because
/// of the step being taken back disappears with it.
#[derive(Clone, Debug, Default)]
pub(super) struct SavedLines {
    runs: Vec<LineRun>,
    /// The list before a step that joined several runs, for the way back.
    kept: VecDeque<(u64, Vec<LineRun>)>,
    /// Undone below the saved text, and applied above it since.
    back: u64,
    forward: u64,
    /// Redo cannot climb above this depth: a new edit replaced that branch.
    floor: u64,
    /// The saved text is not known, for example after crash recovery.
    unknown: bool,
}
impl SavedLines {
    pub fn unknown() -> Self {
        Self { unknown: true, ..Self::default() }
    }
    pub fn runs(&self) -> &[LineRun] {
        if self.unknown { &[] } else { &self.runs }
    }
    pub fn capacity(&self) -> usize {
        self.runs.capacity() + self.kept.iter().map(|(_, runs)| runs.capacity()).sum::<usize>()
    }
    /// `joined` continues the last history step, like a typing burst.
    pub fn edit(&mut self, lines: &[LineRun], joined: bool) {
        if joined {
            let step = self.step();
            fold(&mut self.runs, lines, step, false);
            return;
        }
        if self.forward == 0 {
            self.floor = self.back;
        }
        self.forward += 1;
        self.leave(lines);
    }
    pub fn undo(&mut self, lines: &[LineRun]) {
        let lines = inverse(lines);
        if self.forward > 0 {
            self.return_from(&lines);
            self.forward -= 1;
        } else {
            self.back += 1;
            self.leave(&lines);
        }
    }
    pub fn redo(&mut self, lines: &[LineRun]) {
        if self.forward == 0 && self.back > self.floor {
            self.return_from(lines);
            self.back -= 1;
        } else {
            self.forward += 1;
            self.leave(lines);
        }
    }
    fn step(&self) -> u64 {
        self.back + self.forward
    }
    /// One step further away from the saved text.
    fn leave(&mut self, lines: &[LineRun]) {
        let step = self.step();
        if joins(&self.runs, lines) {
            self.kept.push_back((step, self.runs.clone()));
            while self.kept.iter().map(|(_, runs)| runs.len()).sum::<usize>() > MAX_KEPT_RUNS {
                self.kept.pop_front();
            }
        }
        fold(&mut self.runs, lines, step, false);
    }
    /// The last step away from the saved text is taken back.
    fn return_from(&mut self, lines: &[LineRun]) {
        let step = self.step();
        if self.kept.back().is_some_and(|(kept, _)| *kept == step) {
            self.runs = self.kept.pop_back().expect("checked entry").1;
            return;
        }
        fold(&mut self.runs, lines, step, true);
        self.runs.retain(|run| run.step != step || run.own() != 0);
    }
}

impl Editor {
    /// Changed line runs since the last save, in line order. Empty while there
    /// is no saved text to compare with, as in a new file.
    pub fn changed_lines(&self) -> &[LineRun] {
        if self.document.path.is_none()
            || self.document.representation != crate::hex_session::Representation::DecodedText
        {
            return &[];
        }
        self.saved_lines.runs()
    }
    pub fn line_change(&self, line: u64) -> LineChange {
        let runs = self.changed_lines();
        let mut change = LineChange::default();
        let from = runs.partition_point(|run| run.new.end < line);
        for run in runs[from..].iter().take_while(|run| run.new.start <= line + 1) {
            change.changed |= run.new.contains(&line);
            change.deleted_above |= run.is_deletion() && run.new.start == line;
            change.deleted_below |= run.is_deletion() && run.new.start == line + 1;
        }
        change
    }
    /// Reaching the saved revision clears every mark, whatever led there.
    pub(super) fn settle_saved_lines(&mut self) {
        if !self.document.is_dirty() {
            self.saved_lines = SavedLines::default();
        }
    }
    pub(super) fn track_edit(&mut self, lines: &[LineRun], joined: bool) {
        self.saved_lines.edit(lines, joined);
        if let Some(later) = &mut self.lines_after_request {
            later.edit(lines, joined);
        }
    }
    pub(super) fn track_history(&mut self, lines: &[LineRun], redo: bool) {
        for tracker in std::iter::once(&mut self.saved_lines).chain(&mut self.lines_after_request) {
            if redo { tracker.redo(lines) } else { tracker.undo(lines) }
        }
        self.settle_saved_lines();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A named document whose current text counts as saved.
    fn saved(content: &str) -> Editor {
        let mut editor = Editor::new(Document::new());
        editor.insert_text(content, Duration::ZERO).unwrap();
        editor.document.path = Some("saved.txt".into());
        mark_saved(&mut editor);
        editor
    }
    fn mark_saved(editor: &mut Editor) {
        editor.end_burst();
        editor.document.saved_revision = editor.document.revision;
        editor.settle_saved_lines();
    }
    /// One letter per line: `c` changed, `.` untouched; `^` marks lines deleted before it.
    fn marks(editor: &Editor) -> String {
        let lines = editor.document.buffer.line_count();
        let mut out = String::new();
        for line in 0..lines {
            let change = editor.line_change(line);
            if change.deleted_above {
                out.push('^');
            }
            out.push(if change.changed { 'c' } else { '.' });
            if line + 1 == lines && change.deleted_below {
                out.push('^');
            }
        }
        out
    }
    fn content(editor: &Editor) -> Vec<u8> {
        let mut bytes = Vec::new();
        editor.document.snapshot().write_to(&mut bytes).unwrap();
        bytes
    }
    fn type_at(editor: &mut Editor, at: u64, text: &str, seconds: u64) {
        editor.set_cursors(vec![Cursor::caret(at)], 0).unwrap();
        editor.insert_text(text, Duration::from_secs(seconds)).unwrap();
    }

    #[test]
    fn typing_new_lines_and_deleted_lines_mark_only_themselves_for_every_line_ending() {
        for ending in ["\n", "\r\n", "\r"] {
            let text = ["one", "two", "three", "four"].join(ending);
            let line = |n: usize| (["one", "two", "three", "four"][..n].join(ending).len() + ending.len()) as u64;
            let mut editor = saved(&text);
            editor.document.line_ending = match ending {
                "\n" => crate::DocumentLineEnding::Lf,
                "\r\n" => crate::DocumentLineEnding::CrLf,
                _ => crate::DocumentLineEnding::Cr,
            };
            assert_eq!(marks(&editor), "....");
            type_at(&mut editor, line(1) + 1, "x", 2);
            assert_eq!(marks(&editor), ".c..", "{ending:?}");
            editor.undo().unwrap();
            assert_eq!(marks(&editor), "....");

            editor.set_cursors(vec![Cursor::caret(3)], 0).unwrap();
            editor.newline().unwrap();
            assert_eq!(marks(&editor), ".c...", "Enter at the end of a line adds a line, {ending:?}");
            editor.insert_text("new", Duration::from_secs(9)).unwrap();
            assert_eq!(marks(&editor), ".c...");
            editor.undo().unwrap();
            editor.undo().unwrap();
            assert_eq!(marks(&editor), "....");

            editor.set_cursors(vec![Cursor::caret(line(2))], 0).unwrap();
            editor.delete_lines(1).unwrap();
            assert_eq!(marks(&editor), "..^.", "{ending:?}");
            editor.set_cursors(vec![Cursor::caret(line(2))], 0).unwrap();
            editor.delete_lines(1).unwrap();
            assert!(marks(&editor).ends_with('^'), "deleting the last lines marks the end: {}", marks(&editor));
            editor.undo().unwrap();
            assert_eq!(marks(&editor), "..^.");
            editor.undo().unwrap();
            assert_eq!(marks(&editor), "....");
            assert_eq!(content(&editor), text.as_bytes());
        }
    }

    #[test]
    fn undo_and_redo_keep_other_changes_and_work_across_a_save() {
        let mut editor = saved("a\nb\nc\nd\ne\nf");
        type_at(&mut editor, 0, "1", 2); // line 0
        type_at(&mut editor, 5, "2", 4); // line 2
        assert_eq!(marks(&editor), "c.c...");
        type_at(&mut editor, 1, "3", 6); // line 0 again
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "c.c...", "an older change of the same line stays marked");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "c.....");
        editor.redo().unwrap();
        mark_saved(&mut editor);
        assert_eq!(marks(&editor), "......");
        // Below the saved text: undone lines differ from the file.
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "..c...");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "c.c...");
        editor.redo().unwrap();
        assert_eq!(marks(&editor), "..c...");
        // A new edit there drops the branch that led back to the saved text.
        let end = editor.document.buffer.len();
        type_at(&mut editor, end, "4", 20);
        assert_eq!(marks(&editor), "..c..c");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "..c...");
        editor.redo().unwrap();
        assert_eq!(marks(&editor), "..c..c", "redo applies the new edit, it does not return to the file");
    }

    #[test]
    fn an_edit_over_several_changes_joins_them_and_clears_at_the_saved_text() {
        let mut editor = saved("a\nb\nc\nd\ne\nf\ng");
        type_at(&mut editor, 2, "1", 2);
        type_at(&mut editor, 9, "2", 4);
        assert_eq!(marks(&editor), ".c..c..");
        let all = editor.document.buffer.len();
        editor.set_cursors(vec![Cursor { anchor: 2, head: all - 2, desired_column: None }], 0).unwrap();
        editor.insert_text("z", Duration::from_secs(9)).unwrap();
        assert_eq!(content(&editor), b"a\nz\ng");
        assert_eq!(marks(&editor), ".c.");
        for _ in 0..3 {
            editor.undo().unwrap();
        }
        assert_eq!(marks(&editor), ".......");
        for _ in 0..3 {
            editor.redo().unwrap();
        }
        assert_eq!(marks(&editor), ".c.");
    }

    #[test]
    fn undoing_a_whole_file_edit_brings_the_exact_earlier_marks_back() {
        let mut editor = saved("a\nb\nc\nd\ne\nf\ng");
        type_at(&mut editor, 2, "1", 2);
        type_at(&mut editor, 9, "2", 4);
        let end = editor.document.buffer.len();
        editor.replace_byte_range(0..end, b"all\nnew").unwrap();
        assert_eq!(marks(&editor), "cc");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), ".c..c..");
        editor.redo().unwrap();
        editor.undo().unwrap();
        editor.undo().unwrap();
        assert_eq!(marks(&editor), ".c.....");
    }

    #[test]
    fn multiple_cursors_moved_lines_repeats_and_bulk_edits_mark_their_lines() {
        let mut editor = saved("a\nb\nc\nd\ne");
        editor.set_cursors(vec![Cursor::caret(0), Cursor::caret(4), Cursor::caret(8)], 0).unwrap();
        editor.insert_text("x", Duration::from_secs(2)).unwrap();
        editor.insert_text("y", Duration::from_secs(2)).unwrap();
        assert_eq!(marks(&editor), "c.c.c");
        editor.newline().unwrap();
        assert_eq!(content(&editor), b"xy\na\nb\nxy\nc\nd\nxy\ne");
        assert_eq!(marks(&editor), "cc.cc.cc");
        editor.undo().unwrap();
        editor.undo().unwrap();
        assert_eq!(marks(&editor), ".....", "a typing burst is one step");

        editor.set_cursors(vec![Cursor::caret(2)], 0).unwrap();
        editor.move_lines(true).unwrap();
        assert_eq!(marks(&editor), ".cc..");
        editor.undo().unwrap();
        editor.select_all().unwrap();
        editor.indent(false).unwrap();
        assert_eq!(marks(&editor), "ccccc");
        assert_eq!(editor.changed_lines().len(), 1, "neighbouring lines share one run");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), ".....");

        editor.set_cursors(vec![Cursor::caret(2)], 0).unwrap();
        editor.insert_text("q", Duration::from_secs(40)).unwrap();
        editor.set_cursors(vec![Cursor::caret(editor.document.buffer.len())], 0).unwrap();
        editor.execute("edit.repeat", &CommandArgs::default(), 1).unwrap();
        assert_eq!(content(&editor), b"a\nqb\nc\nd\neq");
        assert_eq!(marks(&editor), ".c..c");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), ".c...");
    }

    #[test]
    fn converting_line_endings_leaves_the_text_of_every_line_unmarked() {
        let mut editor = saved("a\nb\nc");
        editor.convert_line_endings(crate::DocumentLineEnding::CrLf).unwrap();
        assert_eq!(content(&editor), b"a\r\nb\r\nc");
        assert_eq!(marks(&editor), "...");
    }

    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("kwil-saved-lines-{}-{next}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn open(&self, content: &[u8]) -> Editor {
            let path = self.0.join("text.rs");
            std::fs::write(&path, content).unwrap();
            let file = kwil_core_text::TextFile::open(&path).unwrap();
            Editor::new(Document::from_file(path, file).unwrap())
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn save(editor: &mut Editor, while_writing: impl FnOnce(&mut Editor)) {
        let request = editor.save_request(None).unwrap();
        let saved = kwil_core_workspace::save_snapshot(request);
        while_writing(editor);
        editor.finish_save_for_test(saved).unwrap();
    }

    #[test]
    fn a_real_save_clears_the_marks_and_keeps_edits_made_while_it_was_written() {
        let folder = Folder::new();
        let mut editor = folder.open(b"a\r\nb\r\nc\r\nd");
        assert_eq!(marks(&editor), "....");
        type_at(&mut editor, 0, "1", 2);
        save(&mut editor, |_| ());
        assert!(!editor.document.is_dirty());
        assert_eq!(marks(&editor), "....");
        editor.undo().unwrap();
        assert_eq!(marks(&editor), "c...", "below the save the line differs from the file again");
        editor.redo().unwrap();
        assert_eq!(marks(&editor), "....");

        type_at(&mut editor, 4, "2", 4);
        save(&mut editor, |editor| type_at(editor, 8, "3", 6));
        assert!(editor.document.is_dirty());
        assert_eq!(marks(&editor), "..c.", "only the edit the file does not have yet");
        editor.undo().unwrap();
        assert!(!editor.document.is_dirty());
        assert_eq!(marks(&editor), "....");
    }

    #[test]
    fn undoing_below_a_save_that_trimmed_lines_marks_them_and_redo_clears_them() {
        let folder = Folder::new();
        let mut editor = folder.open(b"a\nb\nc\nd");
        editor.settings.editor.trim_trailing_whitespace_on_save = true;
        type_at(&mut editor, 3, "  ", 2);
        save(&mut editor, |_| ());
        assert_eq!(content(&editor), b"a\nb\nc\nd");
        assert_eq!(marks(&editor), "....");
        editor.undo().unwrap();
        assert_eq!(content(&editor), b"a\nb  \nc\nd");
        assert_eq!(marks(&editor), ".c..");
        editor.redo().unwrap();
        assert_eq!(marks(&editor), "....");
    }

    #[test]
    fn legacy_encodings_mark_the_same_lines() {
        use kwil_core_text::{
            decoded_backing::{DecodedBacking, Interpretation},
            encoding::Encoding,
        };
        for (encoding, raw) in [
            (Encoding::for_label("shift_jis").unwrap(), &b"\x93\xfa\x96\x7b\r\n\x8c\xea\r\nabc"[..]),
            (Encoding::UTF16_LE, &b"\xe5\x65\x2c\x67\r\0\n\0\x9e\x8a\r\0\n\0a\0b\0c\0"[..]),
        ] {
            let folder = Folder::new();
            let path = folder.0.join("text.txt");
            std::fs::write(&path, raw).unwrap();
            let file = kwil_core_text::TextFile::open(&path).unwrap();
            let interpretation = Interpretation::new(encoding, 0).unwrap();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let backing = DecodedBacking::prepare(&file, interpretation, &folder.0, &cancel).unwrap();
            let mut editor = Editor::new(Document::from_decoded_file(path, file, backing.snapshot()).unwrap());
            assert_eq!(content(&editor), "日本\r\n語\r\nabc".as_bytes());
            type_at(&mut editor, "日本\r\n".len() as u64, "漢", 2);
            assert_eq!(marks(&editor), ".c.");
            editor.set_cursors(vec![Cursor::caret(6)], 0).unwrap();
            editor.newline().unwrap();
            assert_eq!(marks(&editor), ".cc.");
            editor.undo().unwrap();
            editor.undo().unwrap();
            assert_eq!(marks(&editor), "...");
            drop(editor);
            assert!(backing.try_retire().is_ok());
        }
    }

    #[test]
    fn a_new_file_has_nothing_to_compare_with() {
        let mut editor = Editor::new(Document::new());
        editor.insert_text("text", Duration::ZERO).unwrap();
        assert!(editor.changed_lines().is_empty());
    }

    #[test]
    fn random_edits_and_history_agree_with_a_line_by_line_model() {
        // The model keeps, for every current line, the saved line it still is.
        let base: Vec<String> = (0..40).map(|n| format!("line {n}")).collect();
        let mut editor = saved(&base.join("\n"));
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |limit: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % limit.max(1)
        };
        for step in 0..600 {
            match random(10) {
                0..=2 => drop(editor.undo().unwrap()),
                3 => drop(editor.redo().unwrap()),
                4 => {
                    editor.set_cursors(vec![Cursor::caret(random(editor.document.buffer.len() + 1))], 0).unwrap();
                    editor.newline().unwrap();
                }
                5 => {
                    let start = random(editor.document.buffer.len() + 1);
                    let end = (start + random(30)).min(editor.document.buffer.len());
                    editor.set_cursors(vec![Cursor { anchor: start, head: end, desired_column: None }], 0).unwrap();
                    editor.delete(true, false).unwrap();
                }
                6 => {
                    editor.set_cursors(vec![Cursor::caret(random(editor.document.buffer.len() + 1))], 0).unwrap();
                    editor.delete_lines(1).unwrap();
                }
                _ => {
                    let at = random(editor.document.buffer.len() + 1);
                    type_at(&mut editor, at, &format!("<{step}>"), 1000 + step * 2);
                }
            }
            if step == 300 {
                mark_saved(&mut editor);
            }
            let runs = editor.saved_lines.runs();
            let lines = editor.document.buffer.line_count();
            let mut gained = 0;
            for (index, run) in runs.iter().enumerate() {
                assert!(run.new.end <= lines, "step {step}: {run:?}");
                assert_eq!(run.new.start as i64 - run.old.start as i64, gained, "step {step} run {index}: {runs:?}");
                gained = run.gained();
            }
            if step < 300 {
                assert_eq!(lines as i64 - base.len() as i64, gained, "step {step}");
                let text = String::from_utf8(content(&editor)).unwrap();
                let mut gained = 0;
                let mut next = runs.iter().peekable();
                for (line, now) in text.split('\n').enumerate() {
                    while let Some(run) = next.next_if(|run| run.new.end <= line as u64) {
                        gained = run.gained();
                    }
                    if next.peek().is_some_and(|run| run.new.contains(&(line as u64))) {
                        continue;
                    }
                    assert_eq!(now, base[(line as i64 - gained) as usize], "step {step}: an unmarked line differs");
                }
            }
            if !editor.document.is_dirty() {
                assert!(runs.is_empty());
            }
        }
    }

    #[test]
    fn far_more_places_than_the_limit_stay_bounded_and_lose_no_change() {
        let lines = 3 * MAX_RUNS as u64;
        let mut edits = EditLines::default();
        for line in (0..lines).rev() {
            edits.add(line * 5..line * 5 + 1, 0);
        }
        let runs = edits.finish();
        assert!(runs.len() <= MAX_RUNS);
        let mut tracker = SavedLines::default();
        tracker.edit(&runs, false);
        assert!(tracker.runs().len() <= MAX_RUNS);
        for line in 0..lines {
            let at = tracker.runs().partition_point(|run| run.new.end <= line * 5);
            assert!(tracker.runs()[at].new.contains(&(line * 5)), "changed line {line} lost its mark");
        }
        tracker.undo(&runs);
        assert!(tracker.runs().is_empty());
    }
}
