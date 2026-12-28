//! Quiet helpers beside and behind the text: indent guides, other occurrences
//! of the selected word and changes since the last save. Both row painters use
//! this one model. It only looks at rows on screen, and a comparison with the
//! previous rows names the few that have to be drawn again.
use crate::{Editor, LineChange, View, text, visual_rows::LayoutPage};
use kwil_core_text::Snapshot;
use std::ops::Range;

/// Lines searched past the screen edge for the text around blank lines.
const NEAR_LINES: u64 = 64;
/// Indentation is read from this many bytes at the start of a line.
const INDENT_BYTES: u64 = 1024;
const WORD_BYTES: u64 = 256;
/// Bytes of one wrapped page. Rows with more hide giant unprintable runs.
const PAGE_BYTES: u64 = 256 << 10;
const MAX_OCCURRENCES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AidOptions {
    pub guides: bool,
    /// Off while search highlights its own matches.
    pub occurrences: bool,
    /// Columns on screen; an unwrapped row can be far longer.
    pub columns: usize,
}

/// Guides stand at the columns `0, tab, 2 * tab, …` below `levels * tab`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Guides {
    pub levels: u16,
    /// The guide of the block that holds the caret.
    pub active: Option<u16>,
    /// Columns scrolled out on the left.
    pub hidden: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowAids {
    pub guides: Guides,
    pub change: LineChange,
    /// Occurrences as byte ranges from the start of the row's text.
    pub occurrences: Vec<Range<u64>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    source: (u64, u64, u64, u64),
    /// First row, number of rows and, for a wrapped page, its width.
    place: (u64, u64, usize, u16),
    cursor: (u64, u64),
    tab: u8,
    options: AidOptions,
}

/// One logical line with at least one row on screen.
struct Line {
    number: u64,
    /// Leading columns, or `None` for a blank line.
    indent: Option<u32>,
    hidden: u32,
}

/// The caret's block, for the lines seen so far. Scrolling extends it from the
/// new rows, so rows that stay on screen keep their look.
struct Block {
    source: (u64, u64, u64),
    level: u16,
    lines: Range<u64>,
}

#[derive(Default)]
pub struct EditingAids {
    key: Option<Key>,
    rows: Vec<RowAids>,
    block: Option<Block>,
}

impl EditingAids {
    pub fn row(&self, row: usize) -> Option<&RowAids> {
        self.rows.get(row)
    }

    /// Unwrapped rows. Returns the rows that changed their look, given that the
    /// screen moved by `scroll` rows since the last call.
    pub fn update_lines(&mut self, view: &View, document: u64, options: AidOptions, scroll: i64) -> Vec<usize> {
        let Some(editor) = view.editor() else {
            // A worker holds the editor for a moment; the screen stays as it is.
            let kept = scroll == 0 && self.key.as_ref().is_some_and(|key| key.source.0 == document);
            return if kept { Vec::new() } else { self.clear() };
        };
        // Short rows end before the horizontal position; the longest one has it.
        let across = (0..view.rows()).map(|row| view.line_offset(row)).max().unwrap_or(0);
        let key = Key::new(editor, document, options, (view.top(), across, view.rows(), 0));
        if self.key.as_ref() == Some(&key) {
            return Vec::new();
        }
        let snapshot = editor.document().snapshot();
        let tab = u32::from(key.tab);
        let count = (0..view.rows()).take_while(|&row| view.line(row).is_some()).count();
        let lines: Vec<Line> = if options.guides {
            (0..count)
                .map(|row| {
                    let number = view.top() + row as u64;
                    let offset = view.line_offset(row);
                    if offset == 0 {
                        Line { number, indent: indent(view.line(row).unwrap_or_default(), tab), hidden: 0 }
                    } else {
                        read_line(&snapshot, number, offset, tab)
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let guides = self.guides(editor, &key, &snapshot, &lines);
        let word = options.occurrences.then(|| selected_word(editor, &snapshot)).flatten();
        let rows = (0..count)
            .map(|row| {
                let start = view.line_source(row).map_or(0, |source| source.start);
                let bytes = view.line(row).unwrap_or_default();
                let mut occurrences = Vec::new();
                if let Some(word) = &word {
                    let end = crate::grid::visible_end(bytes, options.columns, usize::from(key.tab)).0;
                    // The last word can begin on screen and end outside.
                    let reach = (end + word.len()).min(bytes.len());
                    find_word(&snapshot, &bytes[..reach], start, word, &mut occurrences);
                    occurrences.truncate(occurrences.partition_point(|hit| hit.start < start + end as u64));
                }
                RowAids {
                    guides: guides.get(row).copied().unwrap_or_default(),
                    change: editor.line_change(view.top() + row as u64),
                    occurrences: occurrences.into_iter().map(|hit| hit.start - start..hit.end - start).collect(),
                }
            })
            .collect();
        self.publish(key, rows, scroll)
    }

    /// Wrapped rows. A continuation row starts with text at the left edge, so
    /// guides stand on the first row of a line only.
    pub fn update_page(
        &mut self,
        editor: &Editor,
        document: u64,
        page: &LayoutPage,
        options: AidOptions,
        scroll: i64,
    ) -> Vec<usize> {
        let visual = page.rows();
        let columns = page.key.geometry.columns;
        let place = (page.anchor.source_byte, u64::from(page.anchor.intra_row_offset), visual.len(), columns);
        let mut key = Key::new(editor, document, options, place);
        key.tab = page.key.geometry.tab_size.min(u16::from(u8::MAX)) as u8;
        if self.key.as_ref() == Some(&key) {
            return Vec::new();
        }
        let snapshot = editor.document().snapshot();
        let tab = u32::from(key.tab);
        let mut lines: Vec<Line> = Vec::new();
        if options.guides {
            for (row, visual) in visual.iter().enumerate() {
                if !visual.continuation {
                    let mut columns = 0;
                    let text = page.atoms(row).iter().find(|atom| {
                        let space = atom.is_tab() || atom.text().bytes().all(|byte| byte == b' ');
                        columns = u32::from(if space { atom.cells.end } else { atom.cells.start });
                        !space
                    });
                    let blank = text.is_none() && visual.hard_line_end;
                    let indent = (!blank).then_some(columns);
                    lines.push(Line { number: visual.logical_line, indent, hidden: 0 });
                } else if row == 0 {
                    lines.push(read_line(&snapshot, visual.logical_line, 0, tab));
                }
            }
        }
        let guides = self.guides(editor, &key, &snapshot, &lines);
        let mut occurrences = Vec::new();
        if options.occurrences
            && let (Some(first), Some(last)) = (visual.first(), visual.last())
            && last.source_coverage.end - first.source_coverage.start <= PAGE_BYTES
            && let Some(word) = selected_word(editor, &snapshot)
            && let Ok(bytes) = text::read(&snapshot, first.source_coverage.start..last.source_coverage.end, PAGE_BYTES)
        {
            find_word(&snapshot, &bytes, first.source_coverage.start, &word, &mut occurrences);
        }
        let first_line = lines.first().map_or(0, |line| line.number);
        let rows = visual
            .iter()
            .map(|row| {
                let source = &row.source_coverage;
                let from = occurrences.partition_point(|hit| hit.end <= source.start);
                let own = if row.continuation { None } else { guides.get((row.logical_line - first_line) as usize) };
                RowAids {
                    guides: own.copied().unwrap_or_default(),
                    change: editor.line_change(row.logical_line),
                    occurrences: occurrences[from..]
                        .iter()
                        .take_while(|hit| hit.start < source.end)
                        .map(|hit| hit.start.max(source.start) - source.start..hit.end.min(source.end) - source.start)
                        .collect(),
                }
            })
            .collect();
        self.publish(key, rows, scroll)
    }

    pub fn clear(&mut self) -> Vec<usize> {
        let changed = (0..self.rows.len()).filter(|&row| self.rows[row] != RowAids::default()).collect();
        *self = Self::default();
        changed
    }

    fn publish(&mut self, key: Key, rows: Vec<RowAids>, scroll: i64) -> Vec<usize> {
        let plain = RowAids::default();
        let changed = (0..rows.len().max(self.rows.len()))
            .filter(|&row| {
                let before = row.checked_add_signed(scroll as isize).and_then(|row| self.rows.get(row));
                rows.get(row).unwrap_or(&plain) != before.unwrap_or(&plain)
            })
            .collect();
        self.key = Some(key);
        self.rows = rows;
        changed
    }

    fn guides(&mut self, editor: &Editor, key: &Key, snapshot: &Snapshot, lines: &[Line]) -> Vec<Guides> {
        let Some(first) = lines.first() else {
            self.block = None;
            return Vec::new();
        };
        let tab = u32::from(key.tab.max(1));
        let levels = levels(snapshot, lines, tab);
        let level = |number: u64| {
            number.checked_sub(first.number).and_then(|index| levels.get(index as usize)).copied().unwrap_or(0)
        };
        let caret = editor.byte_position(editor.primary_cursor().head).map_or(0, |(line, _)| line);
        let source = (key.source.0, key.source.2, caret);
        if self.block.as_ref().is_none_or(|block| block.source != source) {
            self.block = caret
                .checked_sub(first.number)
                .filter(|&index| index < lines.len() as u64)
                .and_then(|index| caret_block(snapshot, lines, &levels, index as usize, tab))
                .map(|(level, lines)| Block { source, level, lines });
        }
        if let Some(block) = &mut self.block {
            while level(block.lines.end) > block.level {
                block.lines.end += 1;
            }
            while block.lines.start > 0 && level(block.lines.start - 1) > block.level {
                block.lines.start -= 1;
            }
        }
        let mut hidden = lines.iter().find(|line| line.indent.is_some()).map_or(0, |line| line.hidden);
        lines
            .iter()
            .zip(&levels)
            .map(|(line, &levels)| {
                if line.indent.is_some() {
                    hidden = line.hidden;
                }
                let block = self.block.as_ref().filter(|block| block.lines.contains(&line.number));
                Guides { levels, active: block.map(|block| block.level), hidden }
            })
            .collect()
    }
}

impl Key {
    fn new(editor: &Editor, document: u64, options: AidOptions, place: (u64, u64, usize, u16)) -> Self {
        let source = editor.document().hex_source(document);
        let cursor = editor.primary_cursor();
        Self {
            source: (document, source.epoch, source.revision, editor.document().saved_revision()),
            place,
            cursor: (cursor.anchor, cursor.head),
            tab: editor.settings.editor.tab_size,
            options,
        }
    }
}

fn next_column(column: u32, byte: u8, tab: u32) -> Option<u32> {
    match byte {
        b' ' => Some(column + 1),
        b'\t' => Some((column / tab.max(1) + 1) * tab.max(1)),
        _ => None,
    }
}
fn indent(bytes: &[u8], tab: u32) -> Option<u32> {
    let mut column = 0;
    for &byte in bytes {
        match next_column(column, byte, tab) {
            Some(next) => column = next,
            None => return Some(column),
        }
    }
    None
}
fn read_line(snapshot: &Snapshot, number: u64, offset: u64, tab: u32) -> Line {
    let bytes = text::line(snapshot, number)
        .and_then(|line| text::read(snapshot, line.start..line.end.min(line.start + INDENT_BYTES), INDENT_BYTES))
        .unwrap_or_default();
    let mut hidden = 0;
    for &byte in bytes.iter().take(offset.min(INDENT_BYTES) as usize) {
        hidden = next_column(hidden, byte, tab).unwrap_or(hidden + 1);
    }
    // The start of an endless blank line counts as text at that column.
    let full = bytes.len() as u64 == INDENT_BYTES;
    Line { number, indent: indent(&bytes, tab).or(full.then_some(INDENT_BYTES as u32)), hidden }
}

/// Indentation of the nearest line with text above or below `from`.
fn near_indent(snapshot: &Snapshot, from: u64, below: bool, tab: u32) -> Option<u32> {
    let last = snapshot.line_count() - 1;
    for distance in 1..=NEAR_LINES {
        let number = if below { from.checked_add(distance).filter(|n| *n <= last) } else { from.checked_sub(distance) };
        if let Some(indent) = read_line(snapshot, number?, 0, tab).indent {
            return Some(indent);
        }
    }
    None
}

fn levels(snapshot: &Snapshot, lines: &[Line], tab: u32) -> Vec<u16> {
    let blank = |line: Option<&Line>| line.filter(|line| line.indent.is_none()).map(|line| line.number);
    let mut below = blank(lines.last()).and_then(|line| near_indent(snapshot, line, true, tab));
    let mut under = vec![None; lines.len()];
    for (index, line) in lines.iter().enumerate().rev() {
        under[index] = below;
        below = line.indent.or(below);
    }
    let mut above = blank(lines.first()).and_then(|line| near_indent(snapshot, line, false, tab));
    lines
        .iter()
        .zip(under)
        .map(|(line, below)| {
            let level = match (line.indent, above, below) {
                (Some(indent), ..) => indent.div_ceil(tab),
                // A blank line belongs to the block it stands in, including
                // the ones right after an opening and before a closing line.
                (None, Some(above), Some(below)) if above == below => above.div_ceil(tab),
                (None, Some(above), Some(below)) => 1 + above.min(below) / tab,
                _ => 0,
            };
            above = line.indent.or(above);
            level.min(u32::from(u16::MAX)) as u16
        })
        .collect()
}

/// The guide to emphasise for the caret line and the lines to start from: the
/// block a line opens or closes, otherwise the innermost block around it.
fn caret_block(
    snapshot: &Snapshot,
    lines: &[Line],
    levels: &[u16],
    index: usize,
    tab: u32,
) -> Option<(u16, Range<u64>)> {
    let number = lines[index].number;
    if let Some(own) = lines[index].indent {
        let near = |mut rest: Box<dyn Iterator<Item = &Line> + '_>, below| {
            let mut edge = number;
            rest.find_map(|line| {
                edge = line.number;
                line.indent
            })
            .or_else(|| near_indent(snapshot, edge, below, tab))
        };
        let level = own.div_ceil(tab).min(u32::from(u16::MAX)) as u16;
        if near(Box::new(lines[index + 1..].iter()), true).is_some_and(|next| next > own) {
            return Some((level, number + 1..number + 1));
        }
        if near(Box::new(lines[..index].iter().rev()), false).is_some_and(|previous| previous > own) {
            return Some((level, number..number));
        }
    }
    levels[index].checked_sub(1).map(|level| (level, number..number + 1))
}

/// The selected text, if it is exactly one whole word. A resting caret does
/// not count: every caret step would then repaint words all over the screen.
fn selected_word(editor: &Editor, snapshot: &Snapshot) -> Option<Vec<u8>> {
    let selection = editor.primary_cursor().selection();
    if selection.is_empty() || selection.end - selection.start > WORD_BYTES {
        return None;
    }
    let word = text::read(snapshot, selection.clone(), WORD_BYTES).ok()?;
    let whole = std::str::from_utf8(&word).is_ok_and(|word| word.chars().all(text::is_word))
        && word_ends(snapshot, &selection).unwrap_or(false);
    whole.then_some(word)
}
fn word_ends(snapshot: &Snapshot, range: &Range<u64>) -> std::io::Result<bool> {
    let word = |at| text::character(snapshot, at).map(|(character, _)| text::is_word(character));
    Ok((range.start == 0 || !word(text::previous(snapshot, range.start)?)?)
        && (range.end == snapshot.len() || !word(range.end)?))
}
fn find_word(snapshot: &Snapshot, bytes: &[u8], start: u64, word: &[u8], hits: &mut Vec<Range<u64>>) {
    let mut at = 0;
    while hits.len() < MAX_OCCURRENCES
        && let Some(next) = bytes[at..].iter().position(|byte| *byte == word[0])
    {
        at += next;
        if bytes[at..].starts_with(word) {
            let hit = start + at as u64..start + (at + word.len()) as u64;
            // Plain neighbours answer at once; only the others need the text.
            let word_at = |index: Option<usize>| {
                let byte = index.and_then(|index| bytes.get(index)).filter(|byte| byte.is_ascii())?;
                Some(text::is_word(char::from(*byte)))
            };
            let whole = match (word_at(at.checked_sub(1)), word_at(Some(at + word.len()))) {
                (Some(true), _) | (_, Some(true)) => false,
                (Some(false), Some(false)) => true,
                _ => word_ends(snapshot, &hit).unwrap_or(false),
            };
            if whole {
                hits.push(hit);
                at += word.len();
                continue;
            }
        }
        at += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cursor, visual_rows::LayoutGeometry};
    use std::time::Duration;

    const ALL: AidOptions = AidOptions { guides: true, occurrences: true, columns: 400 };

    fn view(content: &str, rows: usize) -> View {
        let mut view = View::new(None);
        view.set_rows(rows);
        let damage = view.editor_mut().unwrap().insert_text(content, Duration::ZERO).unwrap();
        view.refresh_after_edit(damage);
        select(&mut view, 0, 0);
        view
    }
    fn select(view: &mut View, anchor: u64, head: u64) {
        let damage =
            view.editor_mut().unwrap().set_cursors(vec![Cursor { anchor, head, desired_column: None }], 0).unwrap();
        view.refresh_after_cursor(damage);
    }
    fn page(snapshot: &Snapshot, geometry: LayoutGeometry) -> LayoutPage {
        use crate::{snapshot_layout_source::SnapshotLayoutSource, visual_rows::*};
        let budget = AllocationBudget::new(MAX_SESSION_BYTES);
        let key = LayoutKey { geometry, ..Default::default() };
        let source = SnapshotLayoutSource::try_new(snapshot.clone(), key.source, &budget)
            .unwrap_or_else(|refused| panic!("{}", refused.error));
        let engine = LayoutEngine::new(budget).unwrap();
        let request = TaskRequest::Fill { key, anchor: TopAnchor::default() };
        match fixtures::drive(source, engine, request, &NoCancellation).1.unwrap().into_page() {
            std::ops::ControlFlow::Continue(page) => page,
            std::ops::ControlFlow::Break(_) => panic!("the fixture returned navigation"),
        }
    }
    /// `|` per guide, `!` for the one of the caret's block.
    fn picture(aids: &EditingAids) -> Vec<String> {
        aids.rows
            .iter()
            .map(|row| (0..row.guides.levels).map(|n| if row.guides.active == Some(n) { '!' } else { '|' }).collect())
            .collect()
    }

    #[test]
    fn guides_follow_tabs_spaces_and_blank_lines() {
        let text = "fn a() {\n    if b {\n\n\t\tc();\n\n    }\n\n    d();\n}\n\nend";
        let mut view = view(text, 20);
        let mut aids = EditingAids::default();
        let changed = aids.update_lines(&view, 1, ALL, 0);
        assert_eq!(picture(&aids), ["", "!", "!|", "!|", "!|", "!", "!", "!", "", "", ""]);
        assert_eq!(changed, (1..8).collect::<Vec<_>>(), "rows without a guide keep their look");
        assert!(aids.update_lines(&view, 1, ALL, 0).is_empty(), "nothing changed, nothing to draw");
        // The caret inside the inner block emphasises the inner guide only.
        select(&mut view, 26, 26);
        assert_eq!(aids.update_lines(&view, 1, ALL, 0), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(picture(&aids), ["", "|", "|!", "|!", "|!", "|", "|", "|", "", "", ""]);
        let off = AidOptions { guides: false, ..ALL };
        assert_eq!(aids.update_lines(&view, 1, off, 0).len(), 7);
        assert!(picture(&aids).iter().all(String::is_empty));
    }

    #[test]
    fn plain_text_has_no_guides_and_no_extra_rows() {
        let mut view = view("one two\n\nthree\nfour", 10);
        let mut aids = EditingAids::default();
        assert!(aids.update_lines(&view, 1, ALL, 0).is_empty());
        select(&mut view, 9, 9);
        assert!(aids.update_lines(&view, 1, ALL, 0).is_empty(), "a moving caret repaints no other row");
    }

    #[test]
    fn scrolling_keeps_the_look_of_rows_that_stay_on_screen() {
        let mut text = String::from("open {\n");
        for n in 0..60 {
            text.push_str(if n % 7 == 3 { "\n" } else { "    body\n" });
        }
        text.push('}');
        let mut view = view(&text, 12);
        select(&mut view, 9, 9);
        let mut aids = EditingAids::default();
        aids.update_lines(&view, 1, ALL, 0);
        for _ in 0..12 {
            let damage = view.scroll(3);
            let changed = aids.update_lines(&view, 1, ALL, damage.scroll);
            assert!(changed.iter().all(|&row| row >= 9), "only the rows scrolled in are new: {changed:?}");
            assert!(aids.rows.iter().all(|row| row.guides.active == Some(0)), "the caret's block goes on");
        }
    }

    #[test]
    fn horizontal_scroll_hides_columns_of_the_indentation() {
        let mut view = view("\t\t\tx\n            y\n\n            z", 6);
        view.set_horizontal_window(1, 4096);
        let mut aids = EditingAids::default();
        aids.update_lines(&view, 1, ALL, 0);
        let hidden: Vec<_> = aids.rows.iter().map(|row| (row.guides.levels, row.guides.hidden)).collect();
        assert_eq!(hidden, [(3, 4), (3, 1), (3, 1), (3, 1)], "one tab is four columns, one space is one");

        let mut view = self::view("\n        x", 4);
        aids.update_lines(&view, 2, ALL, 0);
        assert_eq!(aids.rows[1].guides.hidden, 0);
        view.set_horizontal_window(3, 4096);
        assert_eq!(aids.update_lines(&view, 2, ALL, 0), [0, 1], "a blank row scrolls with the line below it");
        assert!(aids.rows[..2].iter().all(|row| row.guides.hidden == 3), "although it has no text to scroll");
    }

    #[test]
    fn occurrences_are_whole_words_and_follow_the_selection() {
        let mut view = view("word words word_\nword 日本 日本語 日本\r\n(word)\nWord", 10);
        let hits = |aids: &EditingAids| {
            aids.rows.iter().map(|row| row.occurrences.iter().map(|hit| hit.start).collect()).collect::<Vec<Vec<_>>>()
        };
        let mut aids = EditingAids::default();
        aids.update_lines(&view, 1, ALL, 0);
        assert!(hits(&aids).iter().all(Vec::is_empty), "a resting caret stays quiet");
        select(&mut view, 0, 4);
        assert_eq!(aids.update_lines(&view, 1, ALL, 0), [0, 1, 2]);
        assert_eq!(hits(&aids), [vec![0], vec![0], vec![1], vec![]]);
        select(&mut view, 0, 3);
        assert_eq!(aids.update_lines(&view, 1, ALL, 0), [0, 1, 2], "part of a word highlights nothing");
        assert!(hits(&aids).iter().all(Vec::is_empty));
        select(&mut view, 22, 28);
        aids.update_lines(&view, 1, ALL, 0);
        assert_eq!(hits(&aids)[1], [5, 22], "wide characters count by whole words");
        aids.update_lines(&view, 1, AidOptions { occurrences: false, ..ALL }, 0);
        assert!(hits(&aids).iter().all(Vec::is_empty), "search owns the highlight");
    }

    #[test]
    fn a_word_at_the_edge_of_the_visible_window_is_checked_against_the_text_before_it() {
        let mut view = view("xword word\nword", 4);
        view.set_horizontal_window(1, 4096);
        select(&mut view, 11, 15);
        let mut aids = EditingAids::default();
        aids.update_lines(&view, 1, ALL, 0);
        assert_eq!(aids.rows[0].occurrences.iter().map(|hit| hit.start).collect::<Vec<_>>(), [5]);
    }

    #[test]
    fn a_giant_line_and_a_huge_word_stay_bounded() {
        let text = format!("{}\nab ab", "ab ".repeat(100_000));
        let mut view = view(&text, 4);
        select(&mut view, 0, 2);
        let mut aids = EditingAids::default();
        aids.update_lines(&view, 1, ALL, 0);
        assert!(aids.rows[0].occurrences.last().unwrap().start < ALL.columns as u64);
        select(&mut view, 0, 1000);
        aids.update_lines(&view, 1, ALL, 0);
        assert!(aids.rows.iter().all(|row| row.occurrences.is_empty()));
    }

    #[test]
    fn a_wide_row_is_searched_only_as_far_as_the_screen() {
        let mut view = view(&"0,".repeat(20_000), 3);
        select(&mut view, 0, 1);
        let mut aids = EditingAids::default();
        let screen = AidOptions { columns: 101, ..ALL };
        aids.update_lines(&view, 1, screen, 0);
        let hits = &aids.rows[0].occurrences;
        assert_eq!((hits.len(), hits.last()), (51, Some(&(100..101))));
        assert_eq!(aids.update_lines(&view, 1, AidOptions { columns: 11, ..screen }, 0), [0], "a narrower window");
        assert_eq!(aids.rows[0].occurrences.len(), 6);
        // A word that is cut off at the right edge still counts, wide characters too.
        let mut view = self::view("日本 x 日本", 3);
        select(&mut view, 0, 6);
        aids.update_lines(&view, 2, AidOptions { columns: 8, ..ALL }, 0);
        assert_eq!((aids.rows[0].occurrences.len(), &aids.rows[0].occurrences[0]), (1, &(0..6)));
        aids.update_lines(&view, 2, AidOptions { columns: 9, ..ALL }, 0);
        assert_eq!(aids.rows[0].occurrences, [0..6, 9..15]);
    }

    #[test]
    fn wrapped_rows_carry_the_same_aids() {
        let text = "{\n    alpha beta gamma alpha\n\n\tx\n}";
        let mut view = view(text, 10);
        let start = text.find("alpha").unwrap() as u64;
        select(&mut view, start, start + 5);
        let editor = view.editor().unwrap();
        let geometry = LayoutGeometry { columns: 12, rows: 10, tab_size: 4, ..Default::default() };
        let page = page(&editor.document().snapshot(), geometry);
        let mut aids = EditingAids::default();
        aids.update_page(editor, 1, &page, ALL, 0);
        let rows: Vec<_> = page
            .rows()
            .iter()
            .zip(&aids.rows)
            .map(|(row, aids)| {
                let text: Vec<_> = aids
                    .occurrences
                    .iter()
                    .map(|hit| {
                        let at = row.source_coverage.start as usize;
                        text[at + hit.start as usize..at + hit.end as usize].to_owned()
                    })
                    .collect();
                (row.logical_line, row.continuation, aids.guides.levels, text.concat())
            })
            .collect();
        assert_eq!(rows[0], (0, false, 0, String::new()));
        assert_eq!((rows[1].0, rows[1].1, rows[1].2), (1, false, 1));
        assert!(rows.iter().filter(|row| row.1).all(|row| row.2 == 0), "text starts at the edge there: {rows:?}");
        assert_eq!(rows.iter().map(|row| row.3.as_str()).collect::<String>(), "alphaalpha", "split words join up");
        assert_eq!(rows.iter().filter(|row| row.2 == 1).count(), 3, "both lines and the blank one between them");

        // Another width breaks the lines elsewhere, with as many rows on screen.
        let four = |columns| self::page(&editor.document().snapshot(), LayoutGeometry { columns, rows: 4, ..geometry });
        let (narrow, wider) = (four(12), four(14));
        assert_eq!((narrow.rows().len(), wider.rows().len()), (4, 4));
        aids.update_page(editor, 1, &narrow, ALL, 0);
        assert!(!aids.update_page(editor, 1, &wider, ALL, 0).is_empty());
        let mut fresh = EditingAids::default();
        fresh.update_page(editor, 1, &wider, ALL, 0);
        assert_eq!(aids.rows, fresh.rows, "a new width is not taken for the old page");
    }
}
