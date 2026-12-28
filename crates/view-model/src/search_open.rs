//! Opening a folder result. Editing goes on next to open results, so the line
//! that was found may stand somewhere else by now.
use crate::{Workspace, search_session::ResultText};
use kwil_core_text::Snapshot;
use kwil_core_workspace::instance::{OpenFile, OpenFiles};
use std::{io, path::PathBuf};

/// Lines looked at in each direction, and the bytes read for it at most. The
/// input thread does this once per opened result.
const LINES: u64 = 5_000;
const BYTES: u64 = 2 << 20;
const LINE_BYTES: u64 = 64 << 10;

impl Workspace {
    /// Open `path` at the one-based `line`. In a document that is already open,
    /// go to the nearest line that still says what the search found. False when
    /// there is none; the caret is at the old place then.
    pub fn open_search_result(&mut self, path: PathBuf, line: u64, found: Option<&ResultText>) -> io::Result<bool> {
        let open = |line| OpenFiles {
            files: vec![OpenFile { path: path.clone(), line: Some(line), column: Some(1) }],
            wait: None,
        };
        self.open_files(open(line))?;
        let (Some(found), Some(editor)) = (found, self.editor()) else { return Ok(true) };
        match nearest(&editor.document().snapshot(), line, found) {
            Some(now) if now == line => Ok(true),
            Some(now) => self.open_files(open(now)).map(|()| true),
            None => Ok(false),
        }
    }
}

fn nearest(snapshot: &Snapshot, line: u64, found: &ResultText) -> Option<u64> {
    let count = snapshot.line_count();
    let mut budget = BYTES;
    let mut is_line = |row: u64| {
        let start = snapshot.line_start(row).ok()??;
        let end = snapshot.line_start(row + 1).ok()?.unwrap_or(snapshot.len());
        let end = end.min(start + LINE_BYTES);
        budget = budget.checked_sub(end - start)?;
        let mut bytes = Vec::with_capacity((end - start) as usize);
        for chunk in snapshot.chunks(start..end).ok()? {
            bytes.extend_from_slice(&chunk.ok()?);
        }
        Some(found.is_line(&bytes))
    };
    let row = line.saturating_sub(1);
    for distance in 0..=LINES {
        // Text is mostly added, so look further down first.
        let below = row.checked_add(distance).filter(|row| *row < count);
        let above = row.checked_sub(distance).filter(|row| distance != 0 && *row < count);
        if below.is_none() && above.is_none() && distance > row {
            return None;
        }
        for row in [below, above].into_iter().flatten() {
            if is_line(row)? {
                return Some(row + 1);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(text: &str) -> Snapshot {
        let mut buffer = kwil_core_text::Buffer::empty();
        buffer.insert(0, text.as_bytes()).unwrap();
        buffer.snapshot()
    }

    #[test]
    fn a_result_is_found_again_near_its_old_line_by_its_text() {
        let whole = |text: &str| ResultText::new(text.as_bytes(), true).unwrap();
        let text = snapshot("new\nnew\none\r\nneedle first\nthree\nneedle second\n");
        assert_eq!(nearest(&text, 2, &whole("needle first")), Some(4), "moved down by two lines above it");
        assert_eq!(nearest(&text, 4, &whole("needle second")), Some(6));
        assert_eq!(nearest(&text, 9, &whole("one")), Some(3), "lines were removed above it");
        assert_eq!(nearest(&text, 4, &whole("needle first")), Some(4));
        assert_eq!(nearest(&text, 4, &whole("needle")), None, "a longer line is another one");
        // Only the start of a long line is known, cut inside a character.
        let start = ResultText::new(&"needle é".as_bytes()[..8], false).unwrap();
        assert_eq!(nearest(&text, 1, &start), Some(4));
        assert!(ResultText::new(b"caf\xe9", true).is_none(), "undecoded bytes are never compared with text");
        assert_eq!(nearest(&snapshot(""), 7, &whole("x")), None);
        // The search around the old place ends.
        let far = snapshot(&format!("{}needle", "x\n".repeat(LINES as usize + 10)));
        assert_eq!(nearest(&far, 1, &whole("needle")), None);
    }
}
