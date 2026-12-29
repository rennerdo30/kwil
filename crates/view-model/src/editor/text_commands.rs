//! Sort lines, change case and select every match. They read the text they work
//! on into memory, so each has a size limit. Work that can take longer than a
//! frame runs on the document worker (`Workspace::start_text_command`). Text
//! that only moves keeps the bytes of its file.
use super::*;
use kwil_core_text::{Composer, SnapshotImporter, encoding::Encoding};
use std::collections::BTreeSet;
use unicode_segmentation::UnicodeSegmentation;

/// Most text one sort or case change reads. Larger selections are refused.
pub const TEXT_COMMAND_BYTES: u64 = 16 << 20;
/// Most text one search for every match walks through, in small pieces.
pub const MATCH_SCAN_BYTES: u64 = 256 << 20;
/// Up to these sizes a command is done well within a frame, in any encoding.
const INLINE_TEXT_BYTES: u64 = 16 << 10;
const INLINE_LINES: u64 = 1000;
const INLINE_CURSORS: usize = 64;
const INLINE_SCAN_BYTES: u64 = 1 << 20;
const INLINE_WANTED_BYTES: u64 = 1 << 10;
/// Words with no end this close to the caret are left to the worker.
const NEAR_WORD_BYTES: u64 = 2 << 10;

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
}

fn refuse(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
fn too_much() -> io::Error {
    refuse("This is more than 16 MB of text. Select a smaller part and try again.")
}
fn long_word() -> io::Error {
    refuse("This word is too long. Select the part you mean and try again.")
}
/// Text whose bytes depend on what stands before it can only move in pieces.
fn in_pieces(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::FileTooLarge {
        return refuse("ISO-2022-JP text can only be changed in smaller parts. Select fewer lines and try again.");
    }
    error
}

/// Gets the length of each character and its replacement, if there is one.
type Recased<'a> = dyn FnMut(usize, Option<&str>) -> io::Result<()> + 'a;

fn recase(command: TextCommand, text: &str, each: &mut Recased<'_>) -> io::Result<()> {
    match command {
        TextCommand::UpperCase => text.chars().try_for_each(|old| replace(old, old.to_uppercase(), each)),
        TextCommand::LowerCase if !text.contains('Σ') => lower(text, 0, each),
        TextCommand::LowerCase => text.split_word_bounds().try_for_each(|word| lower(word, 0, each)),
        _ => text.split_word_bounds().try_for_each(|word| title(word, each)),
    }
}
fn replace(old: char, new: impl Iterator<Item = char>, each: &mut Recased<'_>) -> io::Result<()> {
    // The longest case mappings have three characters.
    let (mut bytes, mut length) = ([0; 32], 0);
    for character in new {
        length += character.encode_utf8(&mut bytes[length..]).len();
    }
    let new = std::str::from_utf8(&bytes[..length]).expect("encoded characters");
    let same = new.chars().eq(std::iter::once(old));
    each(old.len_utf8(), (!same).then_some(new))
}
/// The characters of `word` from `skip` on in lower case.
fn lower(word: &str, skip: usize, each: &mut Recased<'_>) -> io::Result<()> {
    // A sigma looks different at the end of a word, so the word decides.
    let whole = word.contains('Σ').then(|| word.to_lowercase());
    let mut at = 0;
    for (index, old) in word.chars().enumerate() {
        let end = at + old.to_lowercase().map(char::len_utf8).sum::<usize>();
        if index >= skip {
            match &whole {
                Some(whole) => replace(old, whole[at..end].chars(), each)?,
                None => replace(old, old.to_lowercase(), each)?,
            }
        }
        at = end;
    }
    Ok(())
}
fn title(word: &str, each: &mut Recased<'_>) -> io::Result<()> {
    let first = word.chars().next().unwrap_or_default();
    if first.is_numeric() {
        // `3RD` becomes `3rd`.
        return lower(word, 0, each);
    }
    if !first.is_alphabetic() {
        return word.chars().try_for_each(|old| each(old.len_utf8(), None));
    }
    let mut upper = first.to_uppercase();
    match upper.next().filter(|head| head.is_alphabetic()) {
        // One character can become several: `ﬁ` is `Fi`, not `FI`.
        Some(head) => replace(first, std::iter::once(head).chain(upper.flat_map(char::to_lowercase)), each)?,
        None => replace(first, first.to_uppercase(), each)?,
    }
    lower(word, 1, each)
}

/// Collects the replaced characters as one edit per range and follows the
/// cursors. Characters without a change keep the bytes of the file.
struct Recaser<'a> {
    source: &'a Snapshot,
    importer: &'a SnapshotImporter,
    encoding: Encoding,
    /// Characters the encoding is known to hold.
    known: BTreeSet<char>,
    range: Range<u64>,
    at: u64,
    /// How far text at `at` has moved.
    shift: i64,
    /// Places to follow, sorted, and where the first ones are now.
    places: Vec<u64>,
    moved: Vec<u64>,
    /// First and last replaced byte of this range, with the text between.
    composer: Option<(Range<u64>, Composer<'a>)>,
    edits: Vec<Edit>,
}
impl Recaser<'_> {
    fn pass(&mut self, until: u64) {
        while let Some(place) = self.places.get(self.moved.len()).filter(|place| **place <= until) {
            self.moved.push(place.wrapping_add_signed(self.shift));
        }
    }
    fn begin(&mut self, range: Range<u64>) {
        self.at = range.start;
        self.range = range;
        self.pass(self.at);
    }
    fn character(&mut self, length: u64, new: Option<&str>) -> io::Result<()> {
        self.pass(self.at);
        let end = self.at + length;
        if let Some(new) = new {
            for character in new.chars().filter(|character| !character.is_ascii()) {
                if !self.known.contains(&character) {
                    if !self.encoding.can_encode(character) {
                        let name = self.encoding.name();
                        return Err(refuse(format!(
                            "The result needs \u{201c}{character}\u{201d}, which {name} doesn't have. Nothing was changed."
                        )));
                    }
                    self.known.insert(character);
                }
            }
            if self.composer.is_none() {
                let composer = self.importer.composer(self.source, self.at..self.range.end)?;
                self.composer = Some((self.at..self.at, composer));
            }
            let (done, composer) = self.composer.as_mut().expect("just made");
            composer.keep(done.end..self.at).and_then(|()| composer.text(new)).map_err(in_pieces)?;
            done.end = end;
            self.shift += new.len() as i64 - length as i64;
        }
        self.at = end;
        Ok(())
    }
    fn end(&mut self) -> io::Result<()> {
        self.pass(self.at);
        if let Some((range, composer)) = self.composer.take() {
            let new = composer.finish().map_err(in_pieces)?;
            let length = new.len();
            self.edits.push(Edit { range, insert: Insert::Pieces(new, 0..length) });
        }
        Ok(())
    }
    fn follow(&self, place: u64) -> u64 {
        self.places.binary_search(&place).map_or(place, |index| self.moved[index])
    }
}

/// The lines of a text without their breaks, as ranges of its bytes.
fn split_lines(bytes: &[u8]) -> Vec<Range<u32>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for at in memchr::memchr2_iter(b'\r', b'\n', bytes) {
        if bytes[at] == b'\n' && at > 0 && bytes[at - 1] == b'\r' {
            start = at as u32 + 1;
            continue;
        }
        lines.push(start..at as u32);
        start = at as u32 + 1;
    }
    lines.push(start..bytes.len() as u32);
    lines
}

/// The order of the sorted lines. Letter case does not separate words, and
/// equal lines keep their order.
fn sorted_order(bytes: &[u8], lines: &[Range<u32>], descending: bool) -> Vec<u32> {
    let mut folded = Vec::with_capacity(bytes.len());
    let keys: Vec<Range<u32>> = lines
        .iter()
        .map(|line| {
            let (start, line) = (folded.len() as u32, &bytes[line.start as usize..line.end as usize]);
            if line.is_ascii() {
                folded.extend(line.iter().map(u8::to_ascii_lowercase));
            } else {
                folded.extend_from_slice(String::from_utf8_lossy(line).to_lowercase().as_bytes());
            }
            start..folded.len() as u32
        })
        .collect();
    let key = |line: u32| &folded[keys[line as usize].start as usize..keys[line as usize].end as usize];
    let mut order: Vec<u32> = (0..lines.len() as u32).collect();
    if descending {
        order.sort_by(|a, b| key(*b).cmp(key(*a)));
    } else {
        order.sort_by(|a, b| key(*a).cmp(key(*b)));
    }
    order
}

impl Editor {
    /// Whether the command needs the worker. Refuses what is too large early.
    pub(crate) fn text_command_needs_worker(&self, command: TextCommand) -> io::Result<bool> {
        let s = self.document.snapshot();
        let far = |cursor: &Cursor| if cursor.is_caret() { word_ends_far(&s, cursor.head) } else { Ok(false) };
        match command {
            TextCommand::SelectAllMatches => {
                let cursor = self.primary_cursor();
                let wanted = cursor.selection().end - cursor.selection().start;
                Ok(s.len() > INLINE_SCAN_BYTES
                    || s.len() > INLINE_TEXT_BYTES && wanted > INLINE_WANTED_BYTES
                    || far(cursor)?)
            }
            _ if self.cursors.len() > INLINE_CURSORS => Ok(true),
            TextCommand::SortAscending | TextCommand::SortDescending => {
                let (blocks, size) = self.sort_blocks()?;
                let lines: u64 = blocks.iter().map(|lines| lines.end - lines.start).sum();
                Ok(size > INLINE_TEXT_BYTES || lines > INLINE_LINES)
            }
            _ => {
                for cursor in &self.cursors {
                    if far(cursor)? {
                        return Ok(true);
                    }
                }
                Ok(self.case_ranges()?.1 > INLINE_TEXT_BYTES)
            }
        }
    }

    pub(crate) fn run_text_command(&mut self, command: TextCommand) -> io::Result<Damage> {
        kwil_core_text::with_checked_read_batch(|| match command {
            TextCommand::SortAscending => self.sort_lines(false),
            TextCommand::SortDescending => self.sort_lines(true),
            TextCommand::SelectAllMatches => self.select_all_matches(),
            _ => self.change_case(command),
        })
    }

    /// The lines of each selection, or the whole file without one, and their
    /// size. Selections that share a line are one block.
    fn sort_blocks(&self) -> io::Result<(Vec<Range<u64>>, u64)> {
        let s = self.document.snapshot();
        let mut blocks: Vec<Range<u64>> = Vec::new();
        for selection in self.cursors.iter().filter(|cursor| !cursor.is_caret()).map(Cursor::selection) {
            let start = text::row(&s, selection.start)?;
            let mut end = text::row(&s, selection.end)? + 1;
            // Up to the start of a line does not include that line.
            if s.line_start(end - 1).map_err(io::Error::other)? == Some(selection.end) {
                end = (end - 1).max(start + 1);
            }
            match blocks.last_mut() {
                Some(last) if start < last.end => last.end = last.end.max(end),
                _ => blocks.push(start..end),
            }
        }
        if blocks.is_empty() {
            blocks.push(0..s.line_count());
        }
        // The empty line after a final newline is no line to sort.
        if let Some(last) = blocks.last_mut()
            && last.end == s.line_count()
            && text::line(&s, last.end - 1)?.start == s.len()
        {
            last.end -= 1;
        }
        let mut size = 0;
        for lines in &blocks {
            let end = if lines.is_empty() { 0 } else { text::line(&s, lines.end - 1)?.end };
            size += end.saturating_sub(text::line(&s, lines.start)?.start);
        }
        if size > TEXT_COMMAND_BYTES {
            return Err(too_much());
        }
        Ok((blocks, size))
    }

    fn sort_lines(&mut self, descending: bool) -> io::Result<Damage> {
        let (blocks, _) = self.sort_blocks()?;
        let s = self.document.snapshot();
        let mut edits = Vec::new();
        for lines in &blocks {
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
            // Whole lines changed places, so every block has kept its size.
            if selected {
                editor.primary = blocks.iter().position(|lines| lines.contains(&primary)).unwrap_or(0);
                editor.cursors = blocks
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
                            .or_else(|_| text::line(&after, row).map(|line| line.start));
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
        let content = split_lines(&bytes);
        let order = sorted_order(&bytes, &content, descending);
        let line = |place: usize| content[order[place] as usize].clone();
        let of = |range: Range<u32>| &bytes[range.start as usize..range.end as usize];
        let moved = |place: &usize| of(content[*place].clone()) != of(line(*place));
        let Some(first) = (0..order.len()).find(moved) else { return Ok(None) };
        let last = (first..order.len()).rev().find(moved).expect("a moved line");

        // An empty line between CR and LF would vanish into one CRLF. Such a
        // line then takes the break of its neighbour, so no line gets lost.
        let own_break = |place: usize| content[place].end..content[place + 1].start;
        let mut replaced: BTreeMap<usize, &'static str> = BTreeMap::new();
        let before = if start == 0 { None } else { text::byte(s, start - 1)? };
        let after_cr = |place: usize, replaced: &BTreeMap<usize, &str>| match place.checked_sub(1) {
            None => before == Some(b'\r'),
            Some(previous) => replaced.get(&previous).map_or(of(own_break(previous)), |new| new.as_bytes()) == b"\r",
        };
        for place in first..last {
            if line(place).is_empty() && of(own_break(place)) == b"\n" && after_cr(place, &replaced) {
                replaced.insert(place, "\r");
            }
        }
        // The break after the last moved line stays, so the ones before it give way.
        let next = if last + 1 < content.len() { of(own_break(last)).first().copied() } else { text::byte(s, end)? };
        let mut place = last;
        while next == Some(b'\n') && place > first && line(place).is_empty() && after_cr(place, &replaced) {
            place -= 1;
            replaced.insert(place, "\n");
        }

        let place_of = |range: Range<u32>| start + u64::from(range.start)..start + u64::from(range.end);
        let range = start + u64::from(content[first].start)..start + u64::from(content[last].end);
        let importer = self.document.buffer.snapshot_importer();
        let mut composer = importer.composer(s, range.clone())?;
        let mut fill = || -> io::Result<()> {
            for place in first..=last {
                composer.keep(place_of(line(place)))?;
                match replaced.get(&place) {
                    _ if place == last => {}
                    Some(new) => composer.text(new)?,
                    None => composer.keep(place_of(own_break(place)))?,
                }
            }
            Ok(())
        };
        fill().map_err(in_pieces)?;
        let sorted = composer.finish().map_err(in_pieces)?;
        let length = sorted.len();
        Ok(Some(Edit { range, insert: Insert::Pieces(sorted, 0..length) }))
    }

    /// Selections and the words at carets, without overlaps, and their size.
    fn case_ranges(&self) -> io::Result<(Vec<Range<u64>>, u64)> {
        let s = self.document.snapshot();
        let mut ranges: Vec<Range<u64>> = Vec::with_capacity(self.cursors.len());
        for cursor in &self.cursors {
            let range = if cursor.is_caret() { case_word(&s, cursor.head)? } else { Some(cursor.selection()) };
            let Some(mut range) = range else { continue };
            // A word can reach back over selections inside it.
            while let Some(last) = ranges.last().filter(|last| range.start < last.end) {
                range = range.start.min(last.start)..range.end.max(last.end);
                ranges.pop();
            }
            ranges.push(range);
        }
        let size = ranges.iter().map(|range| range.end - range.start).sum::<u64>();
        if size > TEXT_COMMAND_BYTES {
            return Err(too_much());
        }
        Ok((ranges, size))
    }

    fn change_case(&mut self, command: TextCommand) -> io::Result<Damage> {
        let s = self.document.snapshot();
        let importer = self.document.buffer.snapshot_importer();
        let mut places: Vec<u64> = self.cursors.iter().flat_map(|cursor| [cursor.anchor, cursor.head]).collect();
        places.sort_unstable();
        places.dedup();
        let mut recaser = Recaser {
            source: &s,
            importer: &importer,
            encoding: self.document.encoding.encoding(),
            known: BTreeSet::new(),
            range: 0..0,
            at: 0,
            shift: 0,
            moved: Vec::with_capacity(places.len()),
            places,
            composer: None,
            edits: Vec::new(),
        };
        for range in self.case_ranges()?.0 {
            let bytes = text::read(&s, range.clone(), TEXT_COMMAND_BYTES)?;
            recaser.begin(range);
            for chunk in bytes.utf8_chunks() {
                recase(command, chunk.valid(), &mut |length, new| recaser.character(length as u64, new))?;
                // Bytes that are no text stay exactly as they are.
                recaser.character(chunk.invalid().len() as u64, None)?;
            }
            recaser.end()?;
        }
        recaser.pass(u64::MAX);
        let edits = std::mem::take(&mut recaser.edits);
        self.apply_and_place(edits, |editor| {
            for cursor in &mut editor.cursors {
                let (anchor, head) = (recaser.follow(cursor.anchor), recaser.follow(cursor.head));
                *cursor = Cursor { anchor, head, desired_column: None };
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
        let end = self.document.buffer.len();
        for cursor in &mut self.cursors {
            debug_assert!(cursor.anchor <= end && cursor.head <= end, "{cursor:?} in {end}");
            (cursor.anchor, cursor.head) = (cursor.anchor.min(end), cursor.head.min(end));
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
        // Bytes that are no text also occur inside other characters.
        let broken = std::str::from_utf8(&needle).is_err();
        let mut cursors = Vec::new();
        each_match(&s, &needle, whole, |range| {
            if whole && !text::whole_word(&s, &range)?
                || broken && !(on_character(&s, range.start)? && on_character(&s, range.end)?)
            {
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
    let word = |at| {
        let word = text::word_range(s, at, false)?;
        // The search for its ends gives up here, so the rest would be missed.
        if word.end - word.start < text::WINDOW { Ok(Some(word)) } else { Err(long_word()) }
    };
    if text::is_word(text::character(s, at)?.0) {
        return word(at);
    }
    let before = text::previous(s, at)?;
    if before < at && text::is_word(text::character(s, before)?.0) { word(before) } else { Ok(None) }
}

/// `word_at` with the parts beside an apostrophe, so `don't` stays one word.
fn case_word(s: &Snapshot, at: u64) -> io::Result<Option<Range<u64>>> {
    let Some(mut word) = word_at(s, at)? else { return Ok(None) };
    let apostrophe =
        |at| text::character(s, at).map(|(character, next)| (matches!(character, '\'' | '\u{2019}'), next));
    loop {
        let before = text::previous(s, word.start)?;
        let other = text::previous(s, before)?;
        if before < word.start && other < before && apostrophe(before)?.0 && text::is_word(text::character(s, other)?.0)
        {
            word.start = text::word_range(s, other, false)?.start;
        } else {
            break;
        }
        if word.end - word.start >= text::WINDOW {
            return Err(long_word());
        }
    }
    while let (true, next) = apostrophe(word.end)?
        && text::is_word(text::character(s, next)?.0)
    {
        word.end = text::word_range(s, next, false)?.end;
        if word.end - word.start >= text::WINDOW {
            return Err(long_word());
        }
    }
    Ok(Some(word))
}

/// Whether the word at `at` may be so long that finding its ends takes time.
fn word_ends_far(s: &Snapshot, at: u64) -> io::Result<bool> {
    let start = at.saturating_sub(NEAR_WORD_BYTES);
    let end = at.saturating_add(NEAR_WORD_BYTES).min(s.len());
    let bytes = text::read(s, start..end, 2 * NEAR_WORD_BYTES)?;
    let (left, right) = bytes.split_at((at - start) as usize);
    let ends = |bytes: &[u8]| bytes.iter().any(|byte| byte.is_ascii() && !text::is_word(char::from(*byte)));
    Ok(start > 0 && !ends(left) || end < s.len() && !ends(right))
}

/// Whether `at` stands between two characters and not inside one.
fn on_character(s: &Snapshot, at: u64) -> io::Result<bool> {
    for start in at.saturating_sub(3)..at {
        // A byte that is no text counts as one character of one byte.
        if text::character(s, start)?.1 > at {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every occurrence in order, read once in overlapping windows. `take` says
/// whether it counts; the next one then starts behind it. With `word`, only the
/// start of a word is worth a try.
fn each_match(
    s: &Snapshot,
    needle: &[u8],
    word: bool,
    mut take: impl FnMut(Range<u64>) -> io::Result<bool>,
) -> io::Result<()> {
    let finder = memchr::memmem::Finder::new(needle);
    let length = needle.len() as u64;
    let (mut start, mut from) = (0, 0);
    while start + length <= s.len() {
        let end = (start + 2 * text::WINDOW).min(s.len());
        let bytes = text::read(s, start..end, 2 * text::WINDOW)?;
        let mut at = from.max(start).saturating_sub(start) as usize;
        while let Some(next) = bytes.get(at..).and_then(|rest| finder.find(rest)) {
            at += next;
            let hit = start + at as u64..start + at as u64 + length;
            if take(hit.clone())? {
                from = hit.end;
                at += needle.len();
                continue;
            }
            at += 1;
            while word && bytes.get(at).is_some_and(|byte| byte.is_ascii() && text::is_word(char::from(*byte))) {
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

    /// Opens the bytes the way the app does: decoded, with their encoding.
    fn with_file(raw: &[u8], encoding: Encoding, bom: usize, check: impl FnOnce(&mut Editor)) {
        use kwil_core_text::decoded_backing::{DecodedBacking, Interpretation};
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("kwil-text-commands-{}-{next}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("text.txt");
        std::fs::write(&path, raw).unwrap();
        let file = kwil_core_text::TextFile::open(&path).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let interpretation = Interpretation::new(encoding, bom).unwrap();
        let backing = DecodedBacking::prepare(&file, interpretation, &folder, &cancel).unwrap();
        let mut editor = Editor::new(Document::from_decoded_file(path, file, backing.snapshot()).unwrap());
        check(&mut editor);
        drop(editor);
        assert!(backing.try_retire().is_ok());
        std::fs::remove_dir_all(folder).unwrap();
    }
    fn saved(editor: &Editor) -> Vec<u8> {
        let mut bytes = Vec::new();
        let document = &editor.document;
        kwil_core_text::encoding::write_snapshot(&document.snapshot(), document.save_plan(), &mut bytes).unwrap();
        bytes
    }
    fn named(label: &str) -> Encoding {
        Encoding::for_label(label).unwrap()
    }

    #[test]
    fn legacy_encodings_sort_and_change_case_without_losing_bytes() {
        // The second Shift_JIS line holds a byte that is no character.
        for (encoding, raw, sorted) in [
            (named("shift_jis"), &b"\x93\xfa\r\n\x81\x20z\r\nab"[..], &b"AB\r\n\x93\xfa\r\n\x81\x20Z"[..]),
            (Encoding::UTF16_LE, &b"\xe5\x65\n\0b\0\n\0a\0"[..], &b"A\0\n\0B\0\n\0\xe5\x65"[..]),
        ] {
            with_file(raw, encoding, 0, |editor| {
                editor.select_all().unwrap();
                run(editor, "edit.upperCase").unwrap();
                run(editor, "edit.sortLinesAscending").unwrap();
                assert_eq!(saved(editor), sorted, "{encoding:?}");
                editor.undo().unwrap();
                editor.undo().unwrap();
                assert_eq!(saved(editor), raw);
            });
        }
    }

    #[test]
    fn a_long_iso_2022_jp_sort_is_refused_before_it_makes_saving_slow() {
        let file = |lines: usize| -> Vec<u8> {
            let line = |n: usize| format!("{:05} \x1b$BF|\x1b(B\n", (n * 7919) % lines).into_bytes();
            (0..lines).flat_map(line).collect()
        };
        with_file(&file(400), Encoding::ISO2022_JP, 0, |editor| {
            run(editor, "edit.sortLinesAscending").unwrap();
            assert!(saved(editor).starts_with(b"00000 \x1b$BF|\x1b(B\n00001 "));
        });
        // Every line is a part, and so is its line break.
        with_file(&file(1_100), Encoding::ISO2022_JP, 0, |editor| {
            let before = content(editor);
            let error = editor.execute("edit.sortLinesAscending", &CommandArgs::default(), 1).unwrap_err();
            assert!(error.to_string().contains("smaller parts"), "{error}");
            assert_eq!(content(editor), before);
        });
    }

    #[test]
    fn iso_2022_jp_lines_move_with_their_character_set() {
        with_file(b"\x1b$BF|\x1b(B\nb\n\x1b(I1\x1b(B", Encoding::ISO2022_JP, 0, |editor| {
            run(editor, "edit.sortLinesAscending").unwrap();
            assert_eq!(content(editor), "b\n日\nｱ");
            with_file(&saved(editor), Encoding::ISO2022_JP, 0, |again| assert_eq!(content(again), "b\n日\nｱ"));
        });
    }

    #[test]
    fn a_utf8_file_with_unreadable_bytes_can_be_saved_after_sorting() {
        with_file(b"\xef\xbb\xbfb\x80\na\xe9\n", Encoding::UTF8, 3, |editor| {
            run(editor, "edit.sortLinesAscending").unwrap();
            assert_eq!(saved(editor), b"\xef\xbb\xbfa\xe9\nb\x80\n");
            editor.select_all().unwrap();
            run(editor, "edit.upperCase").unwrap();
            assert_eq!(saved(editor), b"\xef\xbb\xbfA\xe9\nB\x80\n");
        });
    }

    #[test]
    fn changing_case_leaves_the_bytes_of_other_characters_alone() {
        // Characters the encoders of these files do not write, or write differently.
        for (label, raw, upper) in [
            ("euc-jp", &b"a \x8f\xb0\xa2 b"[..], &b"A \x8f\xb0\xa2 B"[..]),
            ("shift_jis", &b"a\x87\x9ab"[..], &b"A\x87\x9aB"[..]),
        ] {
            with_file(raw, named(label), 0, |editor| {
                editor.select_all().unwrap();
                run(editor, "edit.upperCase").unwrap();
                assert_eq!(saved(editor), upper, "{label}");
                editor.undo().unwrap();
                assert_eq!(saved(editor), raw, "{label}");
            });
        }
    }

    #[test]
    fn a_result_the_encoding_cannot_hold_is_refused_before_anything_changes() {
        with_file(b"ab 5 \xb5m", named("windows-1252"), 0, |editor| {
            let revision = editor.document.revision;
            editor.select_all().unwrap();
            assert_eq!(
                run(editor, "edit.upperCase").unwrap_err().to_string(),
                "The result needs \u{201c}\u{39c}\u{201d}, which windows-1252 doesn't have. Nothing was changed."
            );
            assert_eq!((editor.document.revision, saved(editor)), (revision, b"ab 5 \xb5m".to_vec()));
            select(editor, &[(0, 2)]);
            run(editor, "edit.upperCase").unwrap();
            assert_eq!(saved(editor), b"AB 5 \xb5m");
        });
    }

    #[test]
    fn many_legacy_lines_sort_byte_for_byte_with_little_history() {
        let lines: Vec<Vec<u8>> =
            (0..70_001).rev().map(|n| [format!("{n:05} ").as_bytes(), b"\x8f\xb0\xa2"].concat()).collect();
        with_file(&lines.join(&b'\n'), named("euc-jp"), 0, |editor| {
            let before = editor.document.buffer.undo_memory_bytes();
            run(editor, "edit.sortLinesAscending").unwrap();
            let mut sorted = lines.clone();
            sorted.reverse();
            assert!(saved(editor) == sorted.join(&b'\n'), "every line kept its bytes");
            // The text itself is about 1 MB; each line used to cost 600 bytes more.
            let grown = editor.document.buffer.undo_memory_bytes() - before;
            assert!(grown < 12 << 20, "{grown}");
            editor.undo().unwrap();
            assert!(saved(editor) == lines.join(&b'\n'));
        });
    }

    #[test]
    fn no_line_disappears_between_mixed_line_breaks() {
        let mut one = editor("z\rb\n\ny");
        select(&mut one, &[(2, 6)]);
        run(&mut one, "edit.sortLinesAscending").unwrap();
        assert_eq!((one.document.buffer.line_count(), content(&one)), (4, "z\r\rb\ny".into()));
        let lines = |text: &str| -> Vec<String> {
            split_lines(text.as_bytes())
                .into_iter()
                .map(|line| text[line.start as usize..line.end as usize].into())
                .collect()
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |limit: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % limit
        };
        for _ in 0..3000 {
            let mut text = String::new();
            for _ in 0..2 + random(6) {
                text.push_str(["", "", "a", "b"][random(4) as usize]);
                text.push_str(["\n", "\r", "\r\n"][random(3) as usize]);
            }
            let mut editor = editor(&text);
            let count = editor.document.buffer.line_count();
            let mut rows = [random(count), random(count)];
            rows.sort_unstable();
            let start = editor.document.buffer.line_start(rows[0]).unwrap().unwrap();
            let end = text::line(&editor.document.snapshot(), rows[1]).unwrap().end;
            select(&mut editor, &[(start, end)]);
            let id = ["edit.sortLinesAscending", "edit.sortLinesDescending"][random(2) as usize];
            run(&mut editor, id).unwrap();
            let after = content(&editor);
            assert_eq!(editor.document.buffer.line_count(), count, "{text:?} {rows:?} {id} {after:?}");
            let (mut old, mut new) = (lines(&text), lines(&after));
            assert_eq!(old.len() as u64, count);
            old.sort();
            new.sort();
            assert_eq!(old, new, "{text:?} {rows:?} {id} {after:?}");
        }
    }

    #[test]
    fn selections_beside_each_other_sort_on_their_own() {
        let mut editor = editor("b\na\nd\nc\n2\n1");
        select(&mut editor, &[(0, 4), (4, 8), (9, 9)]);
        run(&mut editor, "edit.sortLinesAscending").unwrap();
        assert_eq!(content(&editor), "a\nb\nc\nd\n2\n1", "a caret beside selections sorts nothing");
        assert_eq!(selected(&editor), ["a\nb\n", "c\nd\n"]);
    }

    #[test]
    fn title_case_knows_apostrophes_sigmas_ligatures_and_ordinals() {
        let mut editor = editor("ΩΣ ΟΔΟΣ ﬁne HELLO 3RD don't");
        editor.select_all().unwrap();
        run(&mut editor, "edit.titleCase").unwrap();
        assert_eq!(content(&editor), "Ως Οδος Fine Hello 3rd Don't");
        run(&mut editor, "edit.upperCase").unwrap();
        run(&mut editor, "edit.lowerCase").unwrap();
        assert_eq!(content(&editor), "ως οδος fine hello 3rd don't");
        let end = content(&editor).len() as u64;
        for at in [end, end - 1, end - 2, end - 5] {
            select(&mut editor, &[(at, at)]);
            run(&mut editor, "edit.titleCase").unwrap();
            assert!(content(&editor).ends_with("3rd Don't"), "{at}: {}", content(&editor));
            assert_eq!(editor.primary_cursor().head, at);
            editor.undo().unwrap();
        }
        select(&mut editor, &[(end - 4, end - 3), (end, end)]);
        run(&mut editor, "edit.titleCase").unwrap();
        assert!(content(&editor).ends_with(" Don't"), "a selection and a caret in one word change it once");
        assert_eq!(selected(&editor), ["o", ""]);
    }

    #[test]
    fn a_word_longer_than_the_search_for_its_ends_is_refused() {
        let mut editor = editor(&"a".repeat(200_000));
        for (id, command) in
            [("edit.upperCase", TextCommand::UpperCase), ("edit.selectAllMatches", TextCommand::SelectAllMatches)]
        {
            select(&mut editor, &[(100_000, 100_000)]);
            assert!(editor.text_command_needs_worker(command).unwrap(), "finding its ends takes too long here");
            let error = run(&mut editor, id).unwrap_err().to_string();
            assert_eq!(error, "This word is too long. Select the part you mean and try again.");
        }
        assert!(content(&editor).bytes().all(|byte| byte == b'a'));
    }

    #[test]
    fn an_unreadable_byte_is_not_found_inside_a_character() {
        let mut editor = Editor::new(Document::new());
        editor.replace_byte_range(0..0, "日 本日".as_bytes()).unwrap();
        editor.replace_byte_range(3..3, b"\xa5").unwrap();
        select(&mut editor, &[(3, 4)]);
        run(&mut editor, "edit.selectAllMatches").unwrap();
        assert_eq!(editor.cursors.iter().map(Cursor::selection).collect::<Vec<_>>().len(), 1);
        assert_eq!(editor.primary_cursor().selection(), 3..4);
    }

    #[test]
    fn long_runs_of_one_letter_are_searched_in_one_pass() {
        let mut editor = editor(&"a".repeat(1_000_000));
        select(&mut editor, &[(0, 60_000)]);
        assert!(editor.text_command_needs_worker(TextCommand::SelectAllMatches).unwrap());
        run(&mut editor, "edit.selectAllMatches").unwrap();
        assert_eq!(editor.cursors.len(), 16);
        select(&mut editor, &[(0, 1000)]);
        assert!(!editor.text_command_needs_worker(TextCommand::SelectAllMatches).unwrap());
    }

    #[test]
    fn what_runs_at_once_is_bounded_by_bytes_lines_and_cursors() {
        let mut editor = editor(&"a\n".repeat(3 * INLINE_LINES as usize));
        let sort = |editor: &Editor| editor.text_command_needs_worker(TextCommand::SortAscending).unwrap();
        select(&mut editor, &[(0, 2 * INLINE_LINES)]);
        assert!(!sort(&editor));
        select(&mut editor, &[(0, 2 * INLINE_LINES + 1)]);
        assert!(sort(&editor), "few bytes, but many lines");
        let carets: Vec<_> = (0..=INLINE_CURSORS as u64).map(|line| (2 * line, 2 * line)).collect();
        select(&mut editor, &carets);
        assert!(editor.text_command_needs_worker(TextCommand::UpperCase).unwrap());
        select(&mut editor, &carets[1..]);
        assert!(!editor.text_command_needs_worker(TextCommand::UpperCase).unwrap());
    }

    /// `cargo test --release -p kwil-view-model measure_text_commands -- --ignored --nocapture`
    #[test]
    #[ignore = "prints timings"]
    fn measure_text_commands_at_the_limits_of_the_ui_thread() {
        let time = |name: &str, editor: &mut Editor, id: &str| {
            let command = TextCommand::from_id(id).unwrap();
            let started = std::time::Instant::now();
            let worker = editor.text_command_needs_worker(command).unwrap();
            let checked = started.elapsed();
            let _ = run(editor, id).unwrap();
            println!("{name} {id}: worker={worker} check={checked:?} all={:?}", started.elapsed());
        };
        for (label, letter) in [("utf-8", &b"b"[..]), ("shift_jis", b"\x93\xfa"), ("euc-jp", b"\x8f\xb0\xa2")] {
            let short: Vec<Vec<u8>> =
                (0..INLINE_LINES).rev().map(|n| [n.to_string().as_bytes(), letter].concat()).collect();
            let wide: Vec<Vec<u8>> =
                (0..160).rev().map(|n| [n.to_string().as_bytes(), &letter.repeat(30)].concat()).collect();
            let huge: Vec<Vec<u8>> = (0..500_000).rev().map(|n| [n.to_string().as_bytes(), letter].concat()).collect();
            for (name, lines) in [("short lines", short), ("long lines", wide), ("500,000 lines", huge)] {
                with_file(&lines.join(&b'\n'), named(label), 0, |editor| {
                    editor.set_viewport(0, 60);
                    time(&format!("{label}, {name}"), editor, "edit.sortLinesAscending");
                    editor.select_all().unwrap();
                    time(&format!("{label}, {name}"), editor, "edit.upperCase");
                    let started = std::time::Instant::now();
                    editor.undo().unwrap();
                    editor.undo().unwrap();
                    println!(
                        "  undo {:?}, history {} KB",
                        started.elapsed(),
                        editor.document.buffer.undo_memory_bytes() >> 10
                    );
                });
            }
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
