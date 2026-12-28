//! Sort lines, change case and select every match. They read the text they work
//! on into memory, so each has a size limit. Work that can take longer than a
//! frame runs on the document worker (`Workspace::start_text_command`).
use super::*;
use crate::DocumentEncoding;
use std::{borrow::Cow, cmp::Reverse};
use unicode_segmentation::UnicodeSegmentation;

/// Most text one sort or case change reads. Larger selections are refused.
pub const TEXT_COMMAND_BYTES: u64 = 16 << 20;
/// Most text one search for every match walks through, in small pieces.
pub const MATCH_SCAN_BYTES: u64 = 256 << 20;
/// Up to these sizes a command is done well within a frame.
const INLINE_TEXT_BYTES: u64 = 64 << 10;
const INLINE_SCAN_BYTES: u64 = 1 << 20;
/// In a legacy encoding lines move as pieces of the file, which keeps every
/// original byte. That needs a node per line, so the number of lines is capped.
const PIECE_LINES: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextCommand {
    SortAscending,
    SortDescending,
    UpperCase,
    LowerCase,
    TitleCase,
    SelectAllMatches,
}
impl TextCommand {
    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "edit.sortLinesAscending" => Self::SortAscending,
            "edit.sortLinesDescending" => Self::SortDescending,
            "edit.upperCase" => Self::UpperCase,
            "edit.lowerCase" => Self::LowerCase,
            "edit.titleCase" => Self::TitleCase,
            "edit.selectAllMatches" => Self::SelectAllMatches,
            _ => return None,
        })
    }
    pub(crate) fn done(self) -> &'static str {
        match self {
            Self::SortAscending | Self::SortDescending => "Lines sorted",
            Self::UpperCase | Self::LowerCase | Self::TitleCase => "Case changed",
            Self::SelectAllMatches => "All matches selected",
        }
    }
    fn convert(self, text: &str) -> String {
        match self {
            Self::UpperCase => text.to_uppercase(),
            Self::LowerCase => text.to_lowercase(),
            _ => text.split_word_bounds().map(title).collect(),
        }
    }
}
fn title(word: &str) -> Cow<'_, str> {
    let mut characters = word.chars();
    match characters.next() {
        Some(first) if first.is_alphabetic() => {
            Cow::Owned(first.to_uppercase().chain(characters.as_str().to_lowercase().chars()).collect())
        }
        _ => Cow::Borrowed(word),
    }
}

fn refuse(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn too_much() -> io::Error {
    refuse("This is more than 16 MB of text. Select a smaller part and try again.")
}

/// One converted stretch of text.
struct Converted {
    range: Range<u64>,
    old: String,
    new: String,
}
impl Converted {
    /// The same character position in the new text.
    fn follow(&self, at: u64) -> u64 {
        if at >= self.range.end {
            return self.new.len() as u64;
        }
        let characters =
            self.old.char_indices().take_while(|(index, _)| (*index as u64) < at - self.range.start).count();
        self.new.char_indices().nth(characters).map_or(self.new.len(), |(index, _)| index) as u64
    }
}

impl Editor {
    /// Whether the command needs the worker. Refuses what is too large early.
    pub(crate) fn text_command_needs_worker(&self, command: TextCommand) -> io::Result<bool> {
        if command == TextCommand::SelectAllMatches {
            return Ok(self.document.buffer.len() > INLINE_SCAN_BYTES);
        }
        let sorting = matches!(command, TextCommand::SortAscending | TextCommand::SortDescending);
        let size = if sorting { self.sort_ranges()?.1 } else { self.case_ranges()?.1 };
        Ok(size > INLINE_TEXT_BYTES)
    }

    pub(crate) fn run_text_command(&mut self, command: TextCommand) -> io::Result<Damage> {
        kwil_core_text::with_checked_read_batch(|| match command {
            TextCommand::SortAscending => self.sort_lines(false),
            TextCommand::SortDescending => self.sort_lines(true),
            TextCommand::SelectAllMatches => self.select_all_matches(),
            _ => self.change_case(command),
        })
    }

    /// Selected lines, or the whole file without a selection, and their size.
    fn sort_ranges(&self) -> io::Result<(Vec<Range<u64>>, u64)> {
        let s = self.document.snapshot();
        let mut ranges = if self.cursors.iter().all(Cursor::is_caret) {
            std::iter::once(0..s.line_count()).collect()
        } else {
            self.selected_line_ranges()?
        };
        // The empty line after a final newline is no line to sort.
        if let Some(last) = ranges.last_mut()
            && last.end == s.line_count()
            && text::line(&s, last.end - 1)?.start == s.len()
        {
            last.end -= 1;
        }
        let mut size = 0;
        for range in &ranges {
            let end = if range.is_empty() { 0 } else { text::line(&s, range.end - 1)?.end };
            let start = text::line(&s, range.start)?.start;
            size += end.saturating_sub(start);
        }
        if size > TEXT_COMMAND_BYTES {
            return Err(too_much());
        }
        Ok((ranges, size))
    }

    fn sort_lines(&mut self, descending: bool) -> io::Result<Damage> {
        let (ranges, _) = self.sort_ranges()?;
        let s = self.document.snapshot();
        let mut edits = Vec::new();
        for lines in &ranges {
            edits.extend(self.sorted(&s, lines, descending)?);
        }
        let selected = self.cursors.iter().any(|cursor| !cursor.is_caret());
        let primary = text::row(&s, self.primary_cursor().selection().start)?;
        let places = self
            .cursors
            .iter()
            .map(|cursor| Ok((text::row(&s, cursor.head)?, cursor.head)))
            .collect::<io::Result<Vec<_>>>()?;
        self.apply_and_place(edits, |editor| {
            let after = editor.document.snapshot();
            // Whole lines changed places, so every line range has kept its size.
            if selected {
                editor.primary = ranges.iter().position(|lines| lines.contains(&primary)).unwrap_or(0);
                editor.cursors = ranges
                    .iter()
                    .map(|lines| {
                        let end = after.line_start(lines.end).map_err(io::Error::other)?.unwrap_or(after.len());
                        Ok(Cursor { anchor: text::line(&after, lines.start)?.start, head: end, desired_column: None })
                    })
                    .collect::<io::Result<_>>()?;
            } else {
                let tab = editor.settings.editor.tab_size;
                editor.cursors = places
                    .iter()
                    .map(|&(row, head)| {
                        let column = text::column(&s, head, tab).unwrap_or(0);
                        let at = text::at_column(&after, row, column, tab)
                            .or_else(|_| text::line(&after, row).map(|l| l.start));
                        Ok(Cursor::caret(at?))
                    })
                    .collect::<io::Result<_>>()?;
            }
            Ok(())
        })
    }

    /// The replacement that sorts `lines`, or `None` if they are in order.
    /// Every line break stays where it is; only the text between them moves.
    fn sorted(&self, s: &Snapshot, lines: &Range<u64>, descending: bool) -> io::Result<Option<Edit>> {
        if lines.end - lines.start < 2 {
            return Ok(None);
        }
        let start = text::line(s, lines.start)?.start;
        let end = text::line(s, lines.end - 1)?.end;
        let bytes = text::read(s, start..end, TEXT_COMMAND_BYTES)?;
        let mut content: Vec<Range<usize>> = Vec::new();
        let mut at = 0;
        while let Some(length) = bytes[at..].iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
            content.push(at..at + length);
            at += length + if bytes[at + length..].starts_with(b"\r\n") { 2 } else { 1 };
        }
        content.push(at..bytes.len());

        // Letter case does not separate words; equal lines keep their order.
        let key = |line: &usize| String::from_utf8_lossy(&bytes[content[*line].clone()]).to_lowercase();
        let mut order: Vec<usize> = (0..content.len()).collect();
        if descending {
            order.sort_by_cached_key(|line| Reverse(key(line)));
        } else {
            order.sort_by_cached_key(key);
        }
        let moved = |line: &usize| bytes[content[*line].clone()] != bytes[content[order[*line]].clone()];
        let Some(first) = (0..order.len()).find(moved) else { return Ok(None) };
        let last = (first..order.len()).rev().find(moved).expect("a moved line");

        let range = start + content[first].start as u64..start + content[last].end as u64;
        // Text and line break of each place, as ranges of the current text.
        let parts = (first..=last).flat_map(|place| {
            let line = content[order[place]].clone();
            let line_break = content[place].end..content.get(place + 1).map_or(content[place].end, |next| next.start);
            [line, if place == last { 0..0 } else { line_break }]
        });
        let insert = if matches!(self.document.encoding, DocumentEncoding::Encoded(_)) && last - first < PIECE_LINES {
            let mut sorted = Snapshot::default();
            for part in parts.filter(|part| !part.is_empty()) {
                sorted = sorted.concat(&s.slice(start + part.start as u64..start + part.end as u64)?)?;
            }
            let length = sorted.len();
            Insert::Pieces(sorted, 0..length)
        } else {
            let mut sorted = Vec::with_capacity((range.end - range.start) as usize);
            parts.for_each(|part| sorted.extend_from_slice(&bytes[part]));
            if matches!(self.document.encoding, DocumentEncoding::Encoded(_)) && std::str::from_utf8(&sorted).is_err() {
                return Err(refuse("These lines hold unreadable bytes. Select fewer lines to sort them unchanged."));
            }
            Insert::Bytes(sorted.into())
        };
        Ok(Some(Edit { range, insert }))
    }

    /// Selections, or the word at a caret, and their size.
    fn case_ranges(&self) -> io::Result<(Vec<Range<u64>>, u64)> {
        let s = self.document.snapshot();
        let mut ranges = Vec::with_capacity(self.cursors.len());
        for cursor in &self.cursors {
            let range = if cursor.is_caret() { word_at(&s, cursor.head)? } else { Some(cursor.selection()) };
            // Several carets can stand in one word.
            if let Some(range) = range
                && ranges.last() != Some(&range)
            {
                ranges.push(range);
            }
        }
        let size = ranges.iter().map(|range| range.end - range.start).sum::<u64>();
        if size > TEXT_COMMAND_BYTES {
            return Err(too_much());
        }
        Ok((ranges, size))
    }

    fn change_case(&mut self, command: TextCommand) -> io::Result<Damage> {
        let s = self.document.snapshot();
        let mut converted = Vec::new();
        for range in self.case_ranges()?.0 {
            let bytes = text::read(&s, range.clone(), TEXT_COMMAND_BYTES)?;
            let mut start = range.start;
            for chunk in bytes.utf8_chunks() {
                let (old, end) = (chunk.valid(), start + chunk.valid().len() as u64);
                let new = command.convert(old);
                if new != old {
                    converted.push(Converted { range: start..end, old: old.into(), new });
                }
                // Bytes that are no text stay exactly as they are.
                start = end + chunk.invalid().len() as u64;
            }
            if converted.len() > MAX_CURSORS {
                return Err(refuse("This selection holds too many unreadable bytes to change its case."));
            }
        }
        let edits = converted.iter().map(|part| Edit::bytes(part.range.clone(), part.new.as_bytes())).collect();
        self.apply_and_place(edits, |editor| {
            let mut shift = 0_i128;
            let shifts: Vec<i128> = std::iter::once(0)
                .chain(converted.iter().map(|part| {
                    shift += part.new.len() as i128 - part.old.len() as i128;
                    shift
                }))
                .collect();
            let follow = |at: u64| {
                let index = converted.partition_point(|part| part.range.end < at);
                match converted.get(index).filter(|part| part.range.start <= at) {
                    Some(part) => (part.range.start as i128 + shifts[index]) as u64 + part.follow(at),
                    None => (at as i128 + shifts[index]) as u64,
                }
            };
            for cursor in &mut editor.cursors {
                *cursor = Cursor { anchor: follow(cursor.anchor), head: follow(cursor.head), desired_column: None };
            }
            Ok(())
        })
    }

    /// Apply one undo step and set the cursors from the ones before it,
    /// without scrolling to where the edit itself would have put them.
    pub(super) fn apply_and_place(
        &mut self,
        edits: Vec<Edit>,
        place: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Damage> {
        if edits.is_empty() {
            return Ok(Damage::default());
        }
        let (cursors, primary, top) = (self.cursors.clone(), self.primary, self.top);
        let old_rows = self.cursor_rows()?;
        let s = self.document.snapshot();
        let first = edits.iter().map(|edit| edit.range.start).min().expect("an edit");
        let last = edits.iter().map(|edit| edit.range.end).max().expect("an edit");
        let mut rows = text::row(&s, first)?..text::row(&s, last)? + 1;
        self.end_burst();
        self.apply(edits, None, false)?;
        if s.line_count() != self.document.buffer.line_count() {
            rows.end = u64::MAX;
        }
        self.cursors = cursors;
        self.primary = primary;
        self.top = top;
        if place(self).is_err() {
            // The edit is done; an unreadable file must not leave stale cursors.
            self.cursors = vec![Cursor::caret(first)];
            self.primary = 0;
        }
        self.normalize();
        self.cursors_placed();
        self.finish_damage(old_rows, Some(rows))
    }

    /// A cursor at every occurrence of the selected text, or of the whole word
    /// at the caret.
    fn select_all_matches(&mut self) -> io::Result<Damage> {
        let s = self.document.snapshot();
        let cursor = self.primary_cursor().clone();
        let whole = cursor.is_caret();
        let wanted = if whole { word_at(&s, cursor.head)? } else { Some(cursor.selection()) };
        let wanted = wanted.ok_or_else(|| refuse("Select some text first"))?;
        if wanted.end - wanted.start > text::WINDOW {
            return Err(refuse("The selected text is too long to look for"));
        }
        if s.len() > MATCH_SCAN_BYTES {
            return Err(refuse("This file is too large to select every match. Use Find instead."));
        }
        let needle = text::read(&s, wanted.clone(), text::WINDOW)?;
        let mut cursors = Vec::new();
        each_match(&s, &needle, |range| {
            if whole && !text::whole_word(&s, &range)? {
                return Ok(false);
            }
            if cursors.len() == MAX_CURSORS {
                return Err(refuse("There are more than 4,096 matches. Use Replace to change them all."));
            }
            cursors.push(Cursor { anchor: range.start, head: range.end, desired_column: None });
            Ok(true)
        })?;
        let primary =
            cursors.partition_point(|cursor| cursor.head <= wanted.start).min(cursors.len().saturating_sub(1));
        self.set_cursors(cursors, primary)
    }
}

/// The word a caret stands in or right behind.
fn word_at(s: &Snapshot, at: u64) -> io::Result<Option<Range<u64>>> {
    if text::is_word(text::character(s, at)?.0) {
        return text::word_range(s, at, false).map(Some);
    }
    let before = text::previous(s, at)?;
    if before < at && text::is_word(text::character(s, before)?.0) {
        return text::word_range(s, before, false).map(Some);
    }
    Ok(None)
}

/// Every occurrence in order, read once in overlapping windows. `take` says
/// whether it counts; the next one then starts behind it.
fn each_match(s: &Snapshot, needle: &[u8], mut take: impl FnMut(Range<u64>) -> io::Result<bool>) -> io::Result<()> {
    let length = needle.len() as u64;
    let mut start = 0;
    let mut from = 0;
    while start + length <= s.len() {
        let end = (start + 2 * text::WINDOW).min(s.len());
        let bytes = text::read(s, start..end, 2 * text::WINDOW)?;
        let mut at = from.max(start).saturating_sub(start) as usize;
        while let Some(next) = bytes.get(at..).and_then(|rest| rest.iter().position(|byte| *byte == needle[0])) {
            at += next;
            let hit = start + at as u64..start + at as u64 + length;
            if bytes[at..].starts_with(needle) && take(hit.clone())? {
                from = hit.end;
                at += needle.len();
            } else {
                at += 1;
            }
        }
        if end == s.len() {
            break;
        }
        start = end - length + 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(content: &str) -> Editor {
        let mut editor = Editor::new(Document::new());
        editor.insert_text(content, Duration::ZERO).unwrap();
        editor.end_burst();
        editor
    }
    fn select(editor: &mut Editor, ranges: &[(u64, u64)]) {
        let cursors = ranges.iter().map(|&(anchor, head)| Cursor { anchor, head, desired_column: None }).collect();
        editor.set_cursors(cursors, 0).unwrap();
    }
    fn content(editor: &Editor) -> String {
        let mut bytes = Vec::new();
        editor.document.snapshot().write_to(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn run(editor: &mut Editor, id: &str) -> io::Result<CommandResult> {
        editor.execute(id, &CommandArgs::default(), 1)
    }
    fn selected(editor: &Editor) -> Vec<String> {
        let text = content(editor);
        editor.cursors.iter().map(|c| text[c.selection().start as usize..c.selection().end as usize].into()).collect()
    }

    #[test]
    fn sorting_keeps_line_breaks_in_place_and_is_stable() {
        for ending in ["\n", "\r\n", "\r"] {
            let join = |lines: &[&str]| lines.join(ending);
            let mut editor = editor(&join(&["pear", "Apple", "fig", "apple", "日本", "Éclair"]));
            select(&mut editor, &[(0, 0)]);
            run(&mut editor, "edit.sortLinesAscending").unwrap();
            assert_eq!(content(&editor), join(&["Apple", "apple", "fig", "pear", "Éclair", "日本"]), "{ending:?}");
            run(&mut editor, "edit.sortLinesDescending").unwrap();
            assert_eq!(
                content(&editor),
                join(&["日本", "Éclair", "pear", "fig", "Apple", "apple"]),
                "equal lines stay"
            );
            editor.undo().unwrap();
            editor.undo().unwrap();
            assert_eq!(content(&editor), join(&["pear", "Apple", "fig", "apple", "日本", "Éclair"]));
        }
        let mut mixed = editor("c\r\nb\na\r");
        select(&mut mixed, &[(0, 0)]);
        run(&mut mixed, "edit.sortLinesAscending").unwrap();
        assert_eq!(content(&mixed), "a\r\nb\nc\r", "mixed line breaks and the final one stay where they are");
    }

    #[test]
    fn sorting_works_on_selected_lines_only_and_keeps_them_selected() {
        let mut editor = editor("z\nc\nb\na\ny\n2\n1\nx");
        // From the end of `c` to the end of `a`, and the two numbers up to the next line.
        select(&mut editor, &[(3, 7), (10, 14)]);
        run(&mut editor, "edit.sortLinesAscending").unwrap();
        assert_eq!(content(&editor), "z\na\nb\nc\ny\n1\n2\nx");
        assert_eq!(selected(&editor), ["a\nb\nc\n", "1\n2\n"]);
        let revision = editor.document.revision;
        run(&mut editor, "edit.sortLinesAscending").unwrap();
        assert_eq!(editor.document.revision, revision, "sorted lines are no change");
        editor.undo().unwrap();
        assert_eq!(content(&editor), "z\nc\nb\na\ny\n2\n1\nx", "both parts are one step");
    }

    #[test]
    fn sorting_the_whole_file_neither_moves_the_caret_line_nor_scrolls() {
        let text: Vec<_> = (0..50).rev().map(|n| format!("line {n:02}")).collect();
        let mut editor = editor(&text.join("\n"));
        editor.set_viewport(10, 5);
        select(&mut editor, &[(8 * 12 + 3, 8 * 12 + 3)]);
        let damage = run(&mut editor, "edit.sortLinesAscending").unwrap().damage;
        assert_eq!((editor.top, damage.scroll, damage.full), (10, 0, false));
        assert_eq!(damage.rows, [0, 1, 2, 3, 4]);
        assert_eq!(editor.position_at(editor.primary_cursor().head).unwrap(), (12, 3));
    }

    #[test]
    fn case_changes_are_unicode_aware_and_keep_every_selection() {
        let mut editor = editor("straße don't élan ǆ 日本 tail");
        select(&mut editor, &[(0, 7), (19, 8)]);
        run(&mut editor, "edit.upperCase").unwrap();
        assert_eq!(content(&editor), "STRASSE DON'T ÉLAN ǆ 日本 tail");
        assert_eq!(selected(&editor), ["STRASSE", "DON'T ÉLAN"]);
        assert!(editor.cursors[1].head < editor.cursors[1].anchor, "the direction stays");
        run(&mut editor, "edit.titleCase").unwrap();
        assert_eq!(content(&editor), "Strasse Don't Élan ǆ 日本 tail");
        run(&mut editor, "edit.lowerCase").unwrap();
        assert_eq!(content(&editor), "strasse don't élan ǆ 日本 tail");
        for _ in 0..3 {
            editor.undo().unwrap();
        }
        assert_eq!(content(&editor), "straße don't élan ǆ 日本 tail");
        assert_eq!(selected(&editor), ["straße", "don't élan"]);
    }

    #[test]
    fn a_caret_changes_its_word_and_stays_in_it() {
        let mut editor = editor("one two, three");
        select(&mut editor, &[(1, 1), (2, 2), (7, 7), (8, 8)]);
        run(&mut editor, "edit.upperCase").unwrap();
        assert_eq!(content(&editor), "ONE TWO, three", "two carets in one word change it once");
        assert_eq!(editor.cursors.iter().map(|c| c.head).collect::<Vec<_>>(), [1, 2, 7, 8]);
        select(&mut editor, &[(8, 8)]);
        let revision = editor.document.revision;
        run(&mut editor, "edit.upperCase").unwrap();
        assert_eq!(editor.document.revision, revision, "between words there is nothing to change");
    }

    #[test]
    fn unreadable_bytes_survive_sorting_and_case_changes() {
        let mut editor = Editor::new(Document::new());
        editor.replace_byte_range(0..0, b"b\xff\na\xfeb").unwrap();
        select(&mut editor, &[(0, 6)]);
        run(&mut editor, "edit.upperCase").unwrap();
        run(&mut editor, "edit.sortLinesAscending").unwrap();
        let mut bytes = Vec::new();
        editor.document.snapshot().write_to(&mut bytes).unwrap();
        assert_eq!(bytes, b"A\xfeB\nB\xff");
    }

    #[test]
    fn every_match_gets_a_cursor_and_types_as_one_step() {
        let mut editor = editor("word words word\nWord sword word");
        select(&mut editor, &[(11, 15)]);
        run(&mut editor, "edit.selectAllMatches").unwrap();
        assert_eq!(selected(&editor), ["word"; 5], "selected text matches inside words too");
        assert_eq!(editor.primary_cursor().selection(), 11..15);
        select(&mut editor, &[(2, 2)]);
        run(&mut editor, "edit.selectAllMatches").unwrap();
        assert_eq!(editor.cursors.iter().map(|c| c.head).collect::<Vec<_>>(), [4, 15, 31], "a caret means the word");
        editor.insert_text("日本", Duration::from_secs(5)).unwrap();
        assert_eq!(content(&editor), "日本 words 日本\nWord sword 日本");
        editor.undo().unwrap();
        assert_eq!(content(&editor), "word words word\nWord sword word");
        select(&mut editor, &[(15, 15)]);
        editor.insert_text("  ", Duration::from_secs(9)).unwrap();
        select(&mut editor, &[(17, 17)]);
        assert_eq!(run(&mut editor, "edit.selectAllMatches").unwrap_err().to_string(), "Select some text first");
    }

    #[test]
    fn matches_are_found_across_read_windows() {
        let far = 2 * text::WINDOW as usize - 2;
        let mut editor = editor(&format!("needle{}needle", "x".repeat(far - 6)));
        select(&mut editor, &[(0, 6)]);
        run(&mut editor, "edit.selectAllMatches").unwrap();
        assert_eq!(editor.cursors.iter().map(|c| c.anchor).collect::<Vec<_>>(), [0, far as u64]);
    }

    #[test]
    fn too_much_text_or_too_many_matches_are_refused_without_a_change() {
        let mut editor = editor(&"ab\n".repeat(MAX_CURSORS + 1));
        select(&mut editor, &[(0, 2)]);
        let error = run(&mut editor, "edit.selectAllMatches").unwrap_err().to_string();
        assert_eq!(error, "There are more than 4,096 matches. Use Replace to change them all.");
        assert_eq!(selected(&editor), ["ab"]);

        // One small block, repeated as pieces: a huge text without its memory.
        let mut block = Buffer::empty();
        block.insert(0, "Some line\n".repeat(6000).as_bytes()).unwrap();
        let mut whole = block.snapshot();
        while whole.len() <= TEXT_COMMAND_BYTES {
            whole = whole.concat(&whole).unwrap();
        }
        let end = whole.len();
        editor.apply(vec![Edit { range: 0..0, insert: Insert::Pieces(whole, 0..end) }], None, true).unwrap();
        let revision = editor.document.revision;
        select(&mut editor, &[(0, end)]);
        for id in ["edit.sortLinesAscending", "edit.sortLinesDescending", "edit.upperCase", "edit.titleCase"] {
            assert_eq!(run(&mut editor, id).unwrap_err().to_string(), too_much().to_string(), "{id}");
            assert!(editor.text_command_needs_worker(TextCommand::from_id(id).unwrap()).is_err());
        }
        assert_eq!(editor.document.revision, revision);
        select(&mut editor, &[(0, INLINE_TEXT_BYTES)]);
        assert!(!editor.text_command_needs_worker(TextCommand::UpperCase).unwrap());
        select(&mut editor, &[(0, INLINE_TEXT_BYTES + 1)]);
        assert!(editor.text_command_needs_worker(TextCommand::UpperCase).unwrap());
        assert!(editor.text_command_needs_worker(TextCommand::SelectAllMatches).unwrap());
    }

    #[test]
    fn legacy_encodings_sort_and_change_case_without_losing_bytes() {
        use kwil_core_text::{
            decoded_backing::{DecodedBacking, Interpretation},
            encoding::{Encoding, write_snapshot},
        };
        // The second Shift_JIS line holds a byte that is no character.
        for (encoding, raw, sorted) in [
            (
                Encoding::for_label("shift_jis").unwrap(),
                &b"\x93\xfa\r\n\x81\x20z\r\nab"[..],
                &b"AB\r\n\x93\xfa\r\n\x81\x20Z"[..],
            ),
            (Encoding::UTF16_LE, &b"\xe5\x65\n\0b\0\n\0a\0"[..], &b"A\0\n\0B\0\n\0\xe5\x65"[..]),
        ] {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let folder = std::env::temp_dir().join(format!("kwil-text-commands-{}-{next}", std::process::id()));
            std::fs::create_dir(&folder).unwrap();
            let path = folder.join("text.txt");
            std::fs::write(&path, raw).unwrap();
            let file = kwil_core_text::TextFile::open(&path).unwrap();
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let interpretation = Interpretation::new(encoding, 0).unwrap();
            let backing = DecodedBacking::prepare(&file, interpretation, &folder, &cancel).unwrap();
            let mut editor = Editor::new(Document::from_decoded_file(path, file, backing.snapshot()).unwrap());
            editor.select_all().unwrap();
            run(&mut editor, "edit.upperCase").unwrap();
            run(&mut editor, "edit.sortLinesAscending").unwrap();
            let mut saved = Vec::new();
            write_snapshot(&editor.document.snapshot(), editor.document.save_plan(), &mut saved).unwrap();
            assert_eq!(saved, sorted, "{encoding:?}");
            editor.undo().unwrap();
            editor.undo().unwrap();
            saved.clear();
            write_snapshot(&editor.document.snapshot(), editor.document.save_plan(), &mut saved).unwrap();
            assert_eq!(saved, raw);
            drop(editor);
            assert!(backing.try_retire().is_ok());
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    #[test]
    fn inserted_lines_are_indented_and_one_step() {
        for ending in [crate::DocumentLineEnding::Lf, crate::DocumentLineEnding::CrLf, crate::DocumentLineEnding::Cr] {
            let br = std::str::from_utf8(ending.bytes()).unwrap();
            let before = format!("a{br}    b{br}c");
            let mut editor = editor(&before);
            editor.document.line_ending = ending;
            let middle = 1 + br.len() as u64 + 5;
            select(&mut editor, &[(0, 0), (middle, middle)]);
            run(&mut editor, "edit.insertLineBelow").unwrap();
            assert_eq!(content(&editor), format!("a{br}{br}    b{br}    {br}c"));
            editor.insert_text("x", Duration::from_secs(1)).unwrap();
            assert_eq!(content(&editor), format!("a{br}x{br}    b{br}    x{br}c"));
            editor.undo().unwrap();
            editor.undo().unwrap();
            assert_eq!(content(&editor), before);
            select(&mut editor, &[(middle - 1, middle - 1), (middle, middle)]);
            run(&mut editor, "edit.insertLineAbove").unwrap();
            editor.insert_text("x", Duration::from_secs(5)).unwrap();
            assert_eq!(content(&editor), format!("a{br}    x{br}    b{br}c"), "two carets in one line add one line");
        }
    }
}
