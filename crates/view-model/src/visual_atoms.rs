//! The characters of prepared rows, stored small. Neighbours that differ only in
//! their place share one ten-byte run, and the text of a page is kept once. A
//! window full of ordinary text costs little more than that text.
//!
//! Positions are not stored: a row is read from its start, where the source
//! offset, the text offset and cell 0 are known.
use super::{AccountedVec, AllocationBudget, DISPLAY_BYTES, MAX_COLUMNS, WrapResult};
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomKind {
    Normal,
    InvalidByte,
    Opaque,
}

/// One grapheme cluster in its row, as a frontend sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaintAtom<'a> {
    pub source: Range<u64>,
    pub cells: Range<u16>,
    pub kind: AtomKind,
    text: &'a str,
    tab: bool,
    /// The text is what the source says, byte for byte.
    exact: bool,
}
impl<'a> PaintAtom<'a> {
    pub fn text(&self) -> &'a str {
        self.text
    }
    pub fn is_tab(&self) -> bool {
        self.tab
    }
    /// Compatibility for a CURRENT byte cursor produced by scalar Left/Right.
    /// It does not authorize hits or NEW navigation targets inside a cluster.
    pub fn known_caret_cell(&self, byte: u64) -> Option<u16> {
        if byte == self.source.start {
            return Some(self.cells.start);
        }
        if byte == self.source.end {
            return Some(self.cells.end);
        }
        if !self.exact || !self.source.contains(&byte) {
            return None;
        }
        let local = usize::try_from(byte - self.source.start).ok()?;
        self.text.is_char_boundary(local).then_some(self.cells.start)
    }
}

/// One grapheme cluster on its way into a row.
pub(crate) struct NewAtom {
    pub source: Range<u64>,
    /// Not clipped to the window yet.
    pub cells: Range<u16>,
    pub kind: AtomKind,
    pub payload: [u8; DISPLAY_BYTES],
    pub payload_len: u16,
    pub whitespace: bool,
    pub tab: bool,
    pub byte_exact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunKind {
    Text,
    /// A control character, shown as its number.
    Shown,
    Tab,
    InvalidByte,
    Opaque,
    /// The four numbers are the source length of the one atom that follows,
    /// which is too long for its own field.
    Length,
}

/// `count` atoms, each with this many source bytes, text bytes and cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    count: u16,
    source: u16,
    text: u16,
    cells: u16,
    kind: RunKind,
}
impl Run {
    fn length(bytes: u64) -> Self {
        let part = |shift: u32| (bytes >> shift) as u16;
        Self { count: part(0), source: part(16), text: part(32), cells: part(48), kind: RunKind::Length }
    }
    fn long(self) -> u64 {
        [self.cells, self.text, self.source, self.count]
            .into_iter()
            .fold(0, |bytes, part| bytes << 16 | u64::from(part))
    }
    fn atom_kind(self) -> AtomKind {
        match self.kind {
            RunKind::InvalidByte => AtomKind::InvalidByte,
            RunKind::Opaque => AtomKind::Opaque,
            _ => AtomKind::Normal,
        }
    }
}

/// A place in a row that is being built, to go back to.
#[derive(Clone, Copy)]
pub(crate) struct Mark {
    runs: usize,
    count: u16,
    text: usize,
}

/// The row that is being built. Its storage is used again for the next one.
pub(crate) struct RowText {
    pub(super) runs: AccountedVec<Run>,
    pub(super) text: AccountedVec<u8>,
}
impl RowText {
    pub(crate) fn new(budget: &AllocationBudget) -> WrapResult<Self> {
        let atoms = MAX_COLUMNS + 1;
        Ok(Self {
            runs: AccountedVec::new(budget, 2 * atoms, 2 * atoms * size_of::<Run>())?,
            text: AccountedVec::new(budget, atoms * DISPLAY_BYTES, atoms * DISPLAY_BYTES)?,
        })
    }
    pub(crate) fn clear(&mut self) {
        self.runs.data.clear();
        self.text.data.clear();
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
    pub(crate) fn push(&mut self, atom: &NewAtom) -> WrapResult<()> {
        let bytes = atom.source.end - atom.source.start;
        let source = u16::try_from(bytes).unwrap_or(0);
        if u64::from(source) != bytes {
            self.runs.push(Run::length(bytes))?;
        }
        let kind = match atom.kind {
            AtomKind::InvalidByte => RunKind::InvalidByte,
            AtomKind::Opaque => RunKind::Opaque,
            AtomKind::Normal if atom.tab => RunKind::Tab,
            AtomKind::Normal if atom.byte_exact => RunKind::Text,
            AtomKind::Normal => RunKind::Shown,
        };
        let cells = atom.cells.end - atom.cells.start;
        self.append(
            Run { count: 1, source, text: atom.payload_len, cells, kind },
            &atom.payload[..usize::from(atom.payload_len)],
        )
    }
    /// Characters that all have this many bytes and cells.
    pub(crate) fn push_plain(&mut self, text: &str, bytes: usize, cells: u16) -> WrapResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        let bytes = bytes as u16;
        let count = (text.len() / usize::from(bytes)) as u16;
        self.append(Run { count, source: bytes, text: bytes, cells, kind: RunKind::Text }, text.as_bytes())
    }
    fn append(&mut self, run: Run, text: &[u8]) -> WrapResult<()> {
        self.text.extend(text)?;
        if let Some(last) = self.runs.data.last_mut()
            && run.source != 0
            && (Run { count: run.count, ..*last }) == run
        {
            last.count += run.count;
            return Ok(());
        }
        self.runs.push(run)
    }
    pub(crate) fn mark(&self) -> Mark {
        Mark { runs: self.runs.len(), count: self.runs.last().map_or(0, |run| run.count), text: self.text.len() }
    }
    pub(crate) fn back_to(&mut self, mark: Mark) {
        self.runs.data.truncate(mark.runs);
        self.text.data.truncate(mark.text);
        if let Some(run) = self.runs.data.last_mut() {
            run.count = mark.count;
        }
    }
    pub(crate) fn atoms(&self, source: u64, columns: u16) -> Atoms<'_> {
        Atoms::new(&self.runs, &self.text, source, columns)
    }
}

/// The atoms of one row, from left to right.
#[derive(Clone, Copy)]
pub struct Atoms<'a> {
    runs: &'a [Run],
    text: &'a str,
    source: u64,
    columns: u16,
}
/// Atoms of one kind and size next to each other.
pub(crate) struct Stretch {
    pub source: Range<u64>,
    pub kind: AtomKind,
    /// Of one atom.
    pub bytes: u64,
    cell: u16,
    cells: u16,
}
impl<'a> Atoms<'a> {
    pub(super) fn new(runs: &'a [Run], text: &'a [u8], source: u64, columns: u16) -> Self {
        Self { runs, text: std::str::from_utf8(text).expect("prepared UTF-8 text"), source, columns }
    }
    pub(super) const EMPTY: Self = Self { runs: &[], text: "", source: 0, columns: 0 };
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
    pub fn iter(&self) -> AtomIter<'a> {
        let run = Run { count: 0, source: 0, text: 0, cells: 0, kind: RunKind::Text };
        AtomIter { rest: *self, cell: 0, run, left: 0, bytes: 0 }
    }
    pub fn first(&self) -> Option<PaintAtom<'a>> {
        self.iter().next()
    }
    pub fn last(&self) -> Option<PaintAtom<'a>> {
        self.iter().last()
    }
    pub(crate) fn stretches(&self) -> impl Iterator<Item = Stretch> + use<'a> {
        let (mut runs, mut source, mut cell) = (self.runs.iter(), self.source, 0u16);
        std::iter::from_fn(move || {
            let mut run = *runs.next()?;
            let mut bytes = u64::from(run.source);
            if run.kind == RunKind::Length {
                (bytes, run) = (run.long(), *runs.next()?);
            }
            let from = source;
            source += bytes * u64::from(run.count);
            let stretch = Stretch { source: from..source, kind: run.atom_kind(), bytes, cell, cells: run.cells };
            cell = cell.saturating_add(run.count.saturating_mul(run.cells));
            Some(stretch)
        })
    }
    /// The cells of all atoms that this part of the source touches.
    pub fn cells_of(&self, source: Range<u64>) -> Option<Range<u16>> {
        let columns = self.columns;
        let mut found: Option<Range<u16>> = None;
        if source.is_empty() {
            return None;
        }
        for stretch in self.stretches().skip_while(|stretch| stretch.source.end <= source.start) {
            if stretch.source.start >= source.end {
                break;
            }
            let first = source.start.saturating_sub(stretch.source.start) / stretch.bytes;
            let last = (source.end.min(stretch.source.end) - stretch.source.start).div_ceil(stretch.bytes);
            let at =
                |atom: u64| (u64::from(stretch.cell) + atom * u64::from(stretch.cells)).min(u64::from(columns)) as u16;
            found = Some(found.map_or(at(first), |cells| cells.start)..at(last));
        }
        found
    }
    /// The same characters in the same cells; their place in the source may differ.
    pub(crate) fn looks_like(&self, other: &Atoms<'_>) -> bool {
        self.runs == other.runs && self.text == other.text
    }
}
impl<'a> IntoIterator for Atoms<'a> {
    type Item = PaintAtom<'a>;
    type IntoIter = AtomIter<'a>;
    fn into_iter(self) -> AtomIter<'a> {
        self.iter()
    }
}
impl PartialEq for Atoms<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}
impl std::fmt::Debug for Atoms<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[derive(Clone)]
pub struct AtomIter<'a> {
    rest: Atoms<'a>,
    cell: u16,
    run: Run,
    left: u16,
    bytes: u64,
}
impl<'a> Iterator for AtomIter<'a> {
    type Item = PaintAtom<'a>;
    fn next(&mut self) -> Option<PaintAtom<'a>> {
        if self.left == 0 {
            let (first, rest) = self.rest.runs.split_first()?;
            (self.run, self.bytes, self.rest.runs) = (*first, u64::from(first.source), rest);
            if first.kind == RunKind::Length {
                let (next, rest) = rest.split_first()?;
                (self.run, self.bytes, self.rest.runs) = (*next, first.long(), rest);
            }
            self.left = self.run.count;
        }
        self.left -= 1;
        let (text, rest) = self.rest.text.split_at(usize::from(self.run.text));
        let (start, columns) = (self.cell, self.rest.columns);
        let source = self.rest.source..self.rest.source + self.bytes;
        self.cell = start.saturating_add(self.run.cells);
        (self.rest.text, self.rest.source) = (rest, source.end);
        Some(PaintAtom {
            source,
            // Clipping does not change the endpoints in the source.
            cells: start.min(columns)..self.cell.min(columns),
            kind: self.run.atom_kind(),
            text,
            tab: self.run.kind == RunKind::Tab,
            exact: matches!(self.run.kind, RunKind::Text | RunKind::Tab),
        })
    }
}

/// Characters that never join with a neighbour from this same list, so that no
/// cluster has to be searched between them. Everything else takes the full
/// Unicode rules. `plain_characters_are_clusters_of_their_own` checks them all.
const PLAIN: [(char, char); 22] = [
    (' ', '~'),
    ('\u{a1}', '\u{ac}'),
    ('\u{ae}', '\u{2ff}'),
    ('\u{370}', '\u{377}'),
    ('\u{384}', '\u{482}'),
    ('\u{48a}', '\u{52f}'),
    ('\u{5d0}', '\u{5ea}'),
    ('\u{1e00}', '\u{1fbc}'),
    ('\u{2010}', '\u{2027}'),
    ('\u{2030}', '\u{205e}'),
    ('\u{20a0}', '\u{20bf}'),
    ('\u{2100}', '\u{23ff}'),
    ('\u{2460}', '\u{2bff}'),
    ('\u{3000}', '\u{3029}'),
    ('\u{3030}', '\u{303f}'),
    ('\u{3041}', '\u{3096}'),
    ('\u{309b}', '\u{30ff}'),
    ('\u{3400}', '\u{4dbf}'),
    ('\u{4e00}', '\u{9fff}'),
    ('\u{ac00}', '\u{d7a3}'),
    ('\u{ff01}', '\u{ff9d}'),
    ('\u{ffe0}', '\u{ffe6}'),
];
/// The cells of such a character.
pub(crate) fn plain_cells(c: char) -> Option<u16> {
    if (' '..='~').contains(&c) {
        return Some(1);
    }
    let range = PLAIN.partition_point(|(_, last)| *last < c);
    PLAIN.get(range).filter(|(first, _)| *first <= c)?;
    Some(c.width().unwrap_or(0).max(1) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn plain_characters_are_clusters_of_their_own() {
        assert!(PLAIN.is_sorted_by(|a, b| a.1 < b.0));
        let plain: Vec<char> = PLAIN.iter().flat_map(|&(first, last)| first..=last).collect();
        assert!(plain.len() > 40_000);
        // Every character beside itself, its neighbours in the list, a letter
        // and a syllable, in both orders.
        let mut text = String::new();
        for (index, &c) in plain.iter().enumerate() {
            let next = plain[(index * 7919 + 13) % plain.len()];
            text.extend([c, c, 'a', c, next, '각', c, '가', next, c]);
            let cells = usize::from(plain_cells(c).expect("listed"));
            assert_eq!(cells, UnicodeWidthStr::width(c.to_string().as_str()).max(1), "{c:?}");
            assert!(!c.is_control(), "{c:?}");
        }
        assert!(text.graphemes(true).eq(text.char_indices().map(|(at, c)| &text[at..at + c.len_utf8()])));
        for c in ['\t', '\u{7f}', '\u{a0}', '\u{ad}', '\u{301}', '\u{200d}', '\u{3099}', '\u{ff9e}', '\u{1100}', '👩']
        {
            assert_eq!(plain_cells(c), None, "{c:?}");
        }
    }

    #[test]
    fn a_character_costs_a_few_bytes_and_long_clusters_keep_their_length() {
        assert_eq!(size_of::<Run>(), 10);
        let budget = AllocationBudget::default();
        let mut row = RowText::new(&budget).unwrap();
        row.push_plain("ordinary", 1, 1).unwrap();
        row.push_plain(" words", 1, 1).unwrap();
        assert_eq!((row.runs.len(), row.text.len()), (1, 14));
        let mark = row.mark();
        row.push_plain("日本", 3, 2).unwrap();
        let mut payload = [0; DISPLAY_BYTES];
        payload[0] = b'?';
        for bytes in [300, 70_000, u64::MAX / 4] {
            let atom = NewAtom {
                source: 5..5 + bytes,
                cells: 18..19,
                kind: AtomKind::Opaque,
                payload,
                payload_len: 1,
                whitespace: false,
                tab: false,
                byte_exact: false,
            };
            row.push(&atom).unwrap();
        }
        row.push_plain("z", 1, 1).unwrap();
        let atoms = row.atoms(100, 200);
        let sources: Vec<_> = atoms.iter().map(|atom| atom.source).skip(14).collect();
        let long = 120 + 300 + 70_000;
        let end = long + u64::MAX / 4;
        assert_eq!(sources, [114..117, 117..120, 120..420, 420..long, long..end, end..end + 1]);
        assert_eq!(atoms.cells_of(116..118), Some(14..18));
        assert_eq!(atoms.cells_of(101..102), Some(1..2));
        assert_eq!(atoms.cells_of(420..421), Some(19..20));
        assert_eq!(atoms.cells_of(end..end + 9), Some(21..22));
        assert_eq!(atoms.cells_of(103..103), None);
        assert_eq!(atoms.last().unwrap().text(), "z");
        row.back_to(mark);
        assert_eq!(row.atoms(0, 200).iter().map(|atom| atom.text()).collect::<String>(), "ordinary words");
    }
}
