//! Which lines a formatter changed, and where a cursor belongs afterwards.
use kwil_core_diff::{CancellationToken, Options, compare};
use std::ops::Range;

/// Lines of both texts that are compared when a formatter changed more than
/// blanks. That can take quadratic time, so more lines are one part.
const COMPARED_LINES: usize = 16_384;
/// Every part is an edit of its own, which takes about 0.1 ms.
const MAX_PARTS: usize = 2_048;
/// Blanks looked at around a cursor.
const BLANKS: usize = 1_024;

/// Bytes of the old text and the bytes of the new text that replace them.
pub(super) type Part = (Range<usize>, Range<usize>);

fn content(text: &[u8]) -> impl Iterator<Item = &u8> {
    text.iter().filter(|byte| !byte.is_ascii_whitespace())
}
fn is_break(text: &[u8], at: usize) -> bool {
    text[at] == b'\n' || text[at] == b'\r' && text.get(at + 1) != Some(&b'\n')
}

/// One text, line by line. Behind the last line follows an empty one.
struct Lines<'a> {
    text: &'a [u8],
    line: Range<usize>,
    /// Bytes other than blanks in front of the line, and up to its end.
    before: usize,
    after: usize,
}
impl<'a> Lines<'a> {
    fn new(text: &'a [u8]) -> Self {
        let mut lines = Self { text, line: 0..0, before: 0, after: 0 };
        lines.advance();
        lines
    }
    fn advance(&mut self) {
        let start = self.line.end;
        let end = (start..self.text.len()).find(|at| is_break(self.text, *at)).map_or(self.text.len(), |at| at + 1);
        self.line = start..end;
        self.before = self.after;
        self.after += content(self.bytes()).count();
    }
    fn bytes(&self) -> &'a [u8] {
        &self.text[self.line.clone()]
    }
    fn done(&self) -> bool {
        self.line.is_empty()
    }
}

/// The parts of two texts that differ, in whole lines. With too many of them,
/// or too much to compare, everything between the first and the last
/// difference is one part.
pub(super) fn changed_lines(old: &[u8], new: &[u8]) -> Vec<Part> {
    let (mut left, mut right) = (Lines::new(old), Lines::new(new));
    while !left.done() && left.bytes() == right.bytes() {
        left.advance();
        right.advance();
    }
    let start = left.line.start;
    let (old, new) = (&old[start..], &new[start..]);
    let same = old.iter().rev().zip(new.iter().rev()).take_while(|(old, new)| old == new).count();
    // Only whole lines: the text behind the first line break they share.
    let tail = &old[old.len() - same..];
    let same = (0..same).find(|at| is_break(tail, *at)).map_or(0, |at| same - at - 1);
    let (old, new) = (&old[..old.len() - same], &new[..new.len() - same]);
    let parts = if content(old).eq(content(new)) { reflowed(old, new) } else { rewritten(old, new) };
    let shifted = |range: Range<usize>| start + range.start..start + range.end;
    parts
        .unwrap_or_else(|| vec![(0..old.len(), 0..new.len())])
        .into_iter()
        .map(|(left, right)| (shifted(left), shifted(right)))
        .collect()
}

/// Two texts that differ only in blanks and line breaks, as most formatters
/// leave them: a line is the same one if as much text stands before it. One
/// walk finds them all, however often a line repeats.
fn reflowed(old: &[u8], new: &[u8]) -> Option<Vec<Part>> {
    let (mut left, mut right) = (Lines::new(old), Lines::new(new));
    let mut parts = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    loop {
        let end = left.done() && right.done();
        if end || left.before == right.before && left.bytes() == right.bytes() {
            if let Some((from, to)) = open.take() {
                if parts.len() == MAX_PARTS {
                    return None;
                }
                parts.push((from..left.line.start, to..right.line.start));
            }
            if end {
                return Some(parts);
            }
            left.advance();
            right.advance();
            continue;
        }
        open.get_or_insert((left.line.start, right.line.start));
        // The text that is behind goes on until both are level again.
        let (behind, ahead) = (left.after <= right.after, right.after <= left.after);
        if !left.done() && (behind || right.done()) {
            left.advance();
        }
        if !right.done() && (ahead || left.done()) {
            right.advance();
        }
    }
}

/// Texts with other differences are compared line by line.
fn rewritten(old: &[u8], new: &[u8]) -> Option<Vec<Part>> {
    /// The start of every line and the end of the text.
    fn starts(text: &[u8]) -> Option<Vec<usize>> {
        let mut starts = vec![0];
        starts.extend((0..text.len()).filter(|at| is_break(text, *at)).map(|at| at + 1).take(COMPARED_LINES + 1));
        if starts.last() != Some(&text.len()) {
            starts.push(text.len());
        }
        (starts.len() <= COMPARED_LINES).then_some(starts)
    }
    fn lines<'a>(text: &'a [u8], starts: &[usize]) -> Vec<&'a [u8]> {
        starts.windows(2).map(|line| &text[line[0]..line[1]]).collect()
    }
    let (before, after) = (starts(old)?, starts(new)?);
    let options = Options { max_lines: COMPARED_LINES, ..Options::default() };
    let (left, right) = (lines(old, &before), lines(new, &after));
    let found = compare(&left.as_slice(), &right.as_slice(), &options, &CancellationToken::default()).ok()?;
    let part = |starts: &[usize], lines: &Range<usize>| starts[lines.start]..starts[lines.end];
    let parts = || found.hunks.iter().map(|hunk| (part(&before, &hunk.left), part(&after, &hunk.right))).collect();
    (found.hunks.len() <= MAX_PARTS).then(parts)
}

/// Where places in the old text belong in the new one: at the same text, or as
/// far into the indentation of their line. `places` rise.
pub(super) fn follow(old: &[u8], new: &[u8], parts: &[Part], places: &[usize]) -> Vec<usize> {
    let mut parts = parts.iter().map(|(left, right)| (left.clone(), right.clone())).peekable();
    let mut shift = 0_isize;
    let mut walk: Option<Walk<'_>> = None;
    let mut moved = Vec::with_capacity(places.len());
    for &place in places {
        // The end of a part is the start of the next line, unless the text ends there.
        let passed = |left: &Range<usize>| {
            left.end < place || left.end == place && (left.is_empty() || matches!(old[place - 1], b'\n' | b'\r'))
        };
        while let Some((left, right)) = parts.next_if(|(left, _)| passed(left)) {
            shift += right.len() as isize - left.len() as isize;
            walk = None;
        }
        moved.push(match parts.peek() {
            Some((left, right)) if left.start <= place => {
                let walk = walk.get_or_insert_with(|| Walk::new(&old[left.clone()], &new[right.clone()]));
                right.start + walk.to(place - left.start)
            }
            _ => place.strict_add_signed(shift),
        });
    }
    moved
}

/// Goes through both sides of one part at the same time.
struct Walk<'a> {
    old: &'a [u8],
    new: &'a [u8],
    at: usize,
    /// The end of the same text in `new`.
    reached: usize,
    /// Line starts since that text, and blanks since the last of them.
    lines: usize,
    blanks: usize,
    /// The last answer. Places keep their order, also where text is gone.
    given: usize,
}
impl<'a> Walk<'a> {
    fn new(old: &'a [u8], new: &'a [u8]) -> Self {
        Self { old, new, at: 0, reached: 0, lines: 1, blanks: 0, given: 0 }
    }
    fn to(&mut self, place: usize) -> usize {
        for at in self.at..place {
            if is_break(self.old, at) {
                self.lines += 1;
                self.blanks = 0;
            } else if self.old[at].is_ascii_whitespace() {
                self.blanks += 1;
            } else {
                self.pass(at);
                self.lines = 0;
                self.blanks = 0;
            }
        }
        self.at = place;
        let new = &self.new[self.reached..];
        let gap = &new[..new.iter().take(BLANKS).take_while(|byte| byte.is_ascii_whitespace()).count()];
        // On a line with text, the last line start before that text counts.
        let mut ahead = self.old[place..].iter().take(BLANKS).take_while(|byte| byte.is_ascii_whitespace());
        let wanted = if ahead.any(|byte| matches!(byte, b'\n' | b'\r')) { self.lines } else { usize::MAX };
        let first = (self.reached == 0).then_some(0);
        let starts = first.into_iter().chain((0..gap.len()).filter(|at| is_break(gap, *at)).map(|at| at + 1));
        let line = if self.lines == 0 { 0 } else { starts.take(wanted).last().unwrap_or(0) };
        let blanks = gap[line..].iter().take(self.blanks).take_while(|byte| !matches!(byte, b'\n' | b'\r')).count();
        let place = self.given.max(self.reached + line + blanks);
        // Never inside a character.
        self.given = place + self.new[place..].iter().take_while(|byte| **byte & 0xC0 == 0x80).count();
        self.given
    }

    /// Find the byte at `at` in the new text. Formatters add, remove and
    /// replace single characters such as commas and quotes.
    fn pass(&mut self, at: usize) {
        let next = |text: &[u8], from: usize| {
            let blanks = text[from..].iter().take(BLANKS).take_while(|byte| byte.is_ascii_whitespace()).count();
            text.get(from + blanks).map(|byte| (from + blanks, *byte))
        };
        let Some((found, byte)) = next(self.new, self.reached) else { return };
        let mut end = found + 1;
        if byte != self.old[at] {
            if next(self.old, at + 1).is_some_and(|(_, after)| after == byte) {
                return;
            }
            if let Some((inserted, _)) = next(self.new, end).filter(|(_, after)| *after == self.old[at]) {
                end = inserted + 1;
            }
        }
        self.reached = end;
    }
}
