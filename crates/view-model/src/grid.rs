//! Bounded byte-to-grid layout. Original bytes are never changed.
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Incremental extended-grapheme boundaries. The caller supplies UTF-8 scalar
/// chunks and, when requested, preceding scalar context. No cluster text is
/// retained here: even a gigabyte of combining marks has constant state.
/// `start` must be a known grapheme boundary (line start or an exact wrap
/// checkpoint). An input-window boundary is never an end-of-line boundary.
pub struct GraphemeStepper {
    cursor: unicode_segmentation::GraphemeCursor,
    start: u64,
    length: usize,
    /// The character before is a letter of a flag in the same cluster.
    in_flag: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphemeStep {
    Boundary(u64),
    Scalar(u64),
    Context(u64),
    End,
}

impl GraphemeStepper {
    pub fn new(start: u64, end: u64) -> Result<Self, &'static str> {
        let length = end.checked_sub(start).ok_or("reversed grapheme range")?;
        let length = usize::try_from(length).map_err(|_| "grapheme range exceeds address space")?;
        Ok(Self { cursor: unicode_segmentation::GraphemeCursor::new(0, length, true), start, length, in_flag: false })
    }

    pub fn position(&self) -> u64 {
        self.start + self.cursor.cur_cursor() as u64
    }

    pub fn step(&mut self, at: u64, scalar: &str) -> Result<GraphemeStep, &'static str> {
        use unicode_segmentation::GraphemeIncomplete;
        let local = at.checked_sub(self.start).ok_or("scalar before grapheme stream")?;
        let local = usize::try_from(local).map_err(|_| "scalar offset exceeds address space")?;
        if scalar.chars().count() != 1 {
            return Err("grapheme step requires one complete scalar");
        }
        match self.cursor.next_boundary(scalar, local) {
            Ok(Some(at)) => {
                self.in_flag = false;
                Ok(GraphemeStep::Boundary(self.start + at as u64))
            }
            Ok(None) => Ok(GraphemeStep::End),
            Err(GraphemeIncomplete::NextChunk) => {
                let flag = scalar.starts_with(|c| ('\u{1f1e6}'..='\u{1f1ff}').contains(&c));
                if flag && !self.in_flag {
                    // Behind other text, or another flag, the cursor would count the
                    // letters twice: once here and once in the context it asks for.
                    // One that starts at this flag counts them only there.
                    self.cursor = unicode_segmentation::GraphemeCursor::new(local, self.length, true);
                    if self.cursor.next_boundary(scalar, local) != Err(GraphemeIncomplete::NextChunk) {
                        return Err("invalid grapheme restart");
                    }
                }
                self.in_flag = flag;
                Ok(GraphemeStep::Scalar(self.position()))
            }
            Err(GraphemeIncomplete::PreContext(at)) => Ok(GraphemeStep::Context(self.start + at as u64)),
            Err(_) => Err("invalid grapheme scalar position"),
        }
    }

    pub fn provide_context(&mut self, at: u64, scalar: &str) -> Result<(), &'static str> {
        let local = at.checked_sub(self.start).ok_or("context before grapheme stream")?;
        let local = usize::try_from(local).map_err(|_| "context offset exceeds address space")?;
        if scalar.chars().count() != 1 {
            return Err("grapheme context requires one scalar");
        }
        self.cursor.provide_context(scalar, local);
        Ok(())
    }
}

/// Move a byte window edge to the start of a valid UTF-8 scalar crossing it.
/// Invalid original bytes remain individually visible and editable.
pub fn boundary(bytes: &[u8], position: usize) -> usize {
    let position = position.min(bytes.len());
    for back in 1..=3.min(position) {
        let start = position - back;
        let length = match bytes[start] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => continue,
        };
        if start + length > position
            && start + length <= bytes.len()
            && std::str::from_utf8(&bytes[start..start + length]).is_ok()
        {
            return start;
        }
    }
    position
}

/// A single cell cluster, with byte-exact source coordinates for future hit testing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub column: usize,
    pub width: usize,
    pub bytes: std::ops::Range<usize>,
}

/// Only visits the visible prefix. Both output and grapheme inspection are capped,
/// including adversarial lines made entirely from combining marks.
pub fn cells(bytes: &[u8], columns: usize, tab_size: usize) -> Vec<Cell> {
    let columns = columns.min(4096);
    let limit = bytes.len().min(columns.saturating_mul(256).min(64 * 1024));
    let bytes = &bytes[..boundary(bytes, limit)];
    let mut result = Vec::new();
    visit(bytes, tab_size, |grapheme, range, column, width| {
        if column + width > columns {
            return false;
        }
        let text = match grapheme {
            Some("\t") => "\t".to_owned(),
            Some(g) if !g.chars().any(char::is_control) => {
                let mut end = g.len().min(256);
                while !g.is_char_boundary(end) {
                    end -= 1;
                }
                g[..end].to_owned()
            }
            _ => format!("\\x{:02X}", bytes[range.start]),
        };
        result.push(Cell { text, column, width, bytes: range });
        column + width < columns
    });
    result
}

/// Returns whether all of `bytes` fits within `columns` grid cells, matching
/// `cells(bytes, columns, tab_size)` without allocating per-cell strings.
pub fn fits_in_columns(bytes: &[u8], columns: usize, tab_size: usize) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let columns = columns.min(4096);
    if columns == 0 {
        return false;
    }
    let limit = bytes.len().min(columns.saturating_mul(256).min(64 * 1024));
    let capped = &bytes[..boundary(bytes, limit)];
    let mut last_end = 0;
    visit(capped, tab_size, |_, range, column, width| {
        if column + width > columns {
            return false;
        }
        last_end = range.end;
        column + width < columns
    });
    last_end == bytes.len()
}

/// Byte offset of the shortest-prefix suffix of `bytes` that still fits within
/// `columns` grid cells, aligned to a valid UTF-8 boundary.
pub fn suffix_start(bytes: &[u8], columns: usize, tab_size: usize) -> usize {
    let columns = columns.min(4096);
    if columns == 0 {
        return bytes.len();
    }
    let tail_start = bytes.len().saturating_sub(columns);
    if (tail_start == 0 || bytes[tail_start - 1] < 0x80) && bytes[tail_start..].iter().all(|&b| (32..127).contains(&b))
    {
        return tail_start;
    }
    let (mut left, mut right) = (0, bytes.len());
    while left < right {
        let mid = left + (right - left) / 2;
        let start = boundary(bytes, mid);
        if fits_in_columns(&bytes[start..], columns, tab_size) {
            right = start;
        } else {
            left = mid + 1;
            while boundary(bytes, left) != left {
                left += 1;
            }
        }
    }
    left
}

/// Allocation-free grid column for source `byte` within `bytes` clipped to `columns`.
pub fn column_of_byte(bytes: &[u8], byte: usize, columns: usize, tab_size: usize) -> usize {
    let columns = columns.min(4096);
    if columns == 0 || bytes.is_empty() {
        return 0;
    }
    let n = bytes.len().min(columns);
    let check_len = bytes.len().min(columns.saturating_add(1));
    if bytes[..check_len].iter().all(|&b| (32..127).contains(&b)) {
        return byte.min(n);
    }
    let limit = bytes.len().min(columns.saturating_mul(256).min(64 * 1024));
    let capped = &bytes[..boundary(bytes, limit)];
    let mut answer = None;
    let mut last_col_end = 0;
    visit(capped, tab_size, |_, range, column, width| {
        if column + width > columns {
            return false;
        }
        last_col_end = column + width;
        if byte < range.end {
            answer = Some(column);
            return false;
        }
        column + width < columns
    });
    answer.unwrap_or(last_col_end)
}

/// Allocation-free `(last_byte_end, last_column_end)` of visible cells in `bytes`.
pub fn visible_end(bytes: &[u8], columns: usize, tab_size: usize) -> (usize, usize) {
    let columns = columns.min(4096);
    if columns == 0 || bytes.is_empty() {
        return (0, 0);
    }
    let n = bytes.len().min(columns);
    let check_len = bytes.len().min(columns.saturating_add(1));
    if bytes[..check_len].iter().all(|&b| (32..127).contains(&b)) {
        return (n, n);
    }
    let limit = bytes.len().min(columns.saturating_mul(256).min(64 * 1024));
    let capped = &bytes[..boundary(bytes, limit)];
    let mut last = (0, 0);
    visit(capped, tab_size, |_, range, column, width| {
        if column + width > columns {
            return false;
        }
        last = (range.end, column + width);
        column + width < columns
    });
    last
}

/// Shared allocation-free traversal for drawing and model columns. Callers
/// provide a bounded byte slice; false stops before visiting another cluster.
/// None denotes one invalid original byte, displayed as a four-column escape.
pub fn visit(
    bytes: &[u8],
    tab_size: usize,
    mut visitor: impl FnMut(Option<&str>, std::ops::Range<usize>, usize, usize) -> bool,
) {
    let (mut offset, mut column) = (0, 0);
    while offset < bytes.len() {
        let (valid, bad) = match std::str::from_utf8(&bytes[offset..]) {
            Ok(s) => (s, false),
            Err(e) => (std::str::from_utf8(&bytes[offset..offset + e.valid_up_to()]).unwrap(), true),
        };
        for g in valid.graphemes(true) {
            let width = if g == "\t" {
                tab_size.max(1) - column % tab_size.max(1)
            } else if g.chars().any(char::is_control) {
                4
            } else {
                UnicodeWidthStr::width(g).max(1)
            };
            if !visitor(Some(g), offset..offset + g.len(), column, width) {
                return;
            }
            column += width;
            offset += g.len();
        }
        if bad && offset < bytes.len() {
            if !visitor(None, offset..offset + 1, column, 4) {
                return;
            }
            column += 4;
            offset += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_edges_preserve_valid_scalars_and_keep_invalid_bytes() {
        let bytes = "a界🦀z".as_bytes();
        for position in [2, 3] {
            assert_eq!(boundary(bytes, position), 1);
        }
        for position in [5, 6, 7] {
            assert_eq!(boundary(bytes, position), 4);
        }
        assert_eq!(boundary(bytes, 4), 4);
        assert_eq!(boundary(b"a\xff\xa9z", 2), 2);
    }
    #[test]
    fn one_character_at_a_time_gives_the_same_clusters_as_the_whole_text() {
        let (j, p, d) = ("\u{1f1ef}", "\u{1f1f5}", "\u{1f1e9}");
        let parts =
            [j, p, d, "a", "\u{600}", "\u{301}", "\u{200d}", "\u{1f469}", "\u{915}", "\u{94d}", "\u{1100}", "\u{e33}"];
        for number in 0..parts.len().pow(3) {
            let picked = (0..3).map(|place| parts[number / parts.len().pow(place) % parts.len()]);
            // Two flags behind each choice, for the count that is carried on.
            let text: String = picked.chain([j, p, d, j]).collect();
            let scalar = |at: usize| &text[at..at + text[at..].chars().next().unwrap().len_utf8()];
            let mut stepper = GraphemeStepper::new(7, 7 + text.len() as u64).unwrap();
            let (mut at, mut ends) = (0, Vec::new());
            loop {
                match stepper.step(7 + at as u64, scalar(at)).unwrap() {
                    GraphemeStep::Boundary(end) => ends.push((end - 7) as usize),
                    GraphemeStep::Scalar(next) => at = (next - 7) as usize,
                    GraphemeStep::Context(end) => {
                        let end = (end - 7) as usize;
                        let start = text[..end].char_indices().next_back().unwrap().0;
                        stepper.provide_context(7 + start as u64, &text[start..end]).unwrap();
                    }
                    GraphemeStep::End => break,
                }
                if ends.last() == Some(&text.len()) {
                    break;
                }
            }
            let expected: Vec<_> = text.grapheme_indices(true).map(|(at, cluster)| at + cluster.len()).collect();
            assert_eq!(ends, expected, "{text:?}");
        }
    }
    #[test]
    fn cjk_and_combining_and_emoji_use_grid_columns() {
        let c = cells("A界e\u{301}👩‍💻Z".as_bytes(), 20, 4);
        assert_eq!(
            c.iter().map(|c| (c.text.as_str(), c.column, c.width)).collect::<Vec<_>>(),
            vec![("A", 0, 1), ("界", 1, 2), ("e\u{301}", 3, 1), ("👩‍💻", 4, 2), ("Z", 6, 1)]
        );
        assert_eq!(c[1].bytes, 1..4);
    }
    #[test]
    fn tabs_follow_configured_stops() {
        let c = cells(b"a\tb\tc", 16, 4);
        assert_eq!(
            c.iter().map(|c| (c.column, c.width)).collect::<Vec<_>>(),
            vec![(0, 1), (1, 3), (4, 1), (5, 3), (8, 1)]
        );
        assert_eq!(cells(b"a\tb", 8, 2)[2].column, 2);
    }
    #[test]
    fn invalid_bytes_are_visible_individually() {
        let c = cells(b"A\xff\xc0Z", 20, 4);
        assert_eq!(c.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["A", "\\xFF", "\\xC0", "Z"]);
        assert_eq!(c[1].bytes, 1..2);
        assert_eq!(c[3].column, 9);
    }
    #[test]
    fn viewport_clips_wide_clusters_and_unbounded_marks() {
        assert_eq!(cells("A界Z".as_bytes(), 2, 4).len(), 1);
        let marks = format!("A{}Z", "\u{301}".repeat(100_000));
        let c = cells(marks.as_bytes(), 3, 4);
        assert!(!c.is_empty());
        assert!(c.iter().map(|c| c.text.len()).sum::<usize>() <= 1024);
    }
    #[test]
    fn zero_alloc_helpers_match_cells_across_ascii_tabs_unicode_and_invalid_bytes() {
        let long_ascii = b"x".repeat(70_000);
        let prepend_then_ascii = format!("\u{0600}{}", "a".repeat(20));
        let keycap_tail = b"abc*\xef\xb8\x8f\xe2\x83\xa3";
        let samples: &[&[u8]] = &[
            b"",
            b"hello world",
            b"a\tb\tc\td",
            "a界e\u{301}👩‍💻Z".as_bytes(),
            b"A\xff\xc0\tZ",
            prepend_then_ascii.as_bytes(),
            keycap_tail,
            &long_ascii,
        ];
        for &sample in samples {
            for &cols in &[0usize, 1, 2, 4, 8, 20, 80] {
                for &tab in &[2usize, 4] {
                    let expected_cells = cells(sample, cols, tab);
                    let expected_end = (
                        expected_cells.last().map_or(0, |c| c.bytes.end),
                        expected_cells.last().map_or(0, |c| c.column + c.width),
                    );
                    assert_eq!(visible_end(sample, cols, tab), expected_end);
                    assert_eq!(fits_in_columns(sample, cols, tab), expected_end.0 == sample.len());
                    for byte in [0, 1, 2, 3, 4, 5, 10, sample.len().saturating_sub(1), sample.len(), sample.len() + 5] {
                        let expected_col = expected_cells
                            .iter()
                            .find(|c| byte < c.bytes.end)
                            .map_or_else(|| expected_end.1, |c| c.column);
                        assert_eq!(column_of_byte(sample, byte, cols, tab), expected_col);
                    }
                    if sample.len() <= 256 {
                        let expected_suffix = {
                            let (mut left, mut right) = (0, sample.len());
                            while left < right {
                                let mid = left + (right - left) / 2;
                                let start = boundary(sample, mid);
                                let c = cells(&sample[start..], cols, tab);
                                if c.last().map_or(0, |cell| cell.bytes.end) == sample.len() - start {
                                    right = start;
                                } else {
                                    left = mid + 1;
                                    while boundary(sample, left) != left {
                                        left += 1;
                                    }
                                }
                            }
                            left
                        };
                        assert_eq!(suffix_start(sample, cols, tab), expected_suffix);
                    }
                }
            }
        }
    }
}
