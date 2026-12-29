//! Opening a folder result. Editing goes on next to open results, so the line
//! that was found may stand somewhere else by now.
use crate::{Workspace, search_session::ResultText};
use kwil_core_text::{Snapshot, line_ends};
use kwil_core_workspace::instance::{OpenFile, OpenFiles};
use std::{io, ops::Range, path::PathBuf};

/// Lines and bytes looked at in each direction. The input thread does this when
/// a result is opened, so it has to be over within a few milliseconds.
const LINES: usize = 5_000;
const BYTES: u64 = 1 << 20;
/// Read first: most lines did not move and are shorter.
const ONE_LINE: u64 = 4 << 10;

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
        let document = editor.document();
        let Some(text) = found.text(document.encoding.encoding()) else { return Ok(true) };
        match nearest(&document.snapshot(), line, &text, found.whole()) {
            Some(now) if now == line => Ok(true),
            Some(now) => self.open_files(open(now)).map(|()| true),
            None => Ok(false),
        }
    }
}

/// The one-based line nearest to `line` that says `text`, or contains it if only
/// a part of the line is known.
fn nearest(snapshot: &Snapshot, line: u64, text: &str, whole: bool) -> Option<u64> {
    let says = |line: &[u8], complete: bool| {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        if whole { complete && line == text.as_bytes() } else { String::from_utf8_lossy(line).contains(text) }
    };
    let len = snapshot.len();
    let row = line.saturating_sub(1).min(snapshot.line_count().checked_sub(1)?);
    let at = snapshot.line_start(row).ok()??;
    // The lines from the old place on. The last one may go on after `bytes`.
    let below = |bytes: &[u8], lines: usize| {
        let mut start = 0;
        let ends = line_ends(bytes).map(|end| (end, true)).chain([(bytes.len(), at + bytes.len() as u64 == len)]);
        ends.take(lines).position(|(end, complete)| says(&bytes[std::mem::replace(&mut start, end)..end], complete))
    };
    let first = read(snapshot, at..len.min(at + ONE_LINE))?;
    if below(&first, 1).is_some() {
        return Some(row + 1);
    }
    let down = below(&read(snapshot, at..len.min(at + BYTES))?, LINES + 1);
    // Above, only a line that is nearer than the one below counts: text is
    // mostly added. The first line may have begun before `bytes`.
    let from = at.saturating_sub(BYTES);
    let bytes = read(snapshot, from..at)?;
    let mut end = bytes.len();
    let starts = line_ends(&bytes).rev().skip(1).map(|start| (start, true)).chain([(0, from == 0)]);
    let nearer = if at == 0 { 0 } else { down.map_or(LINES, |down| down.saturating_sub(1)) };
    let up = starts
        .take(nearer)
        .position(|(start, complete)| says(&bytes[start..std::mem::replace(&mut end, start)], complete));
    let up = up.map(|up| row - up as u64);
    up.or(down.map(|down| row + down as u64 + 1))
}

fn read(snapshot: &Snapshot, range: Range<u64>) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity((range.end - range.start) as usize);
    for chunk in snapshot.chunks(range).ok()? {
        bytes.extend_from_slice(&chunk.ok()?);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kwil_core_text::encoding::Encoding;

    fn snapshot(text: &str) -> Snapshot {
        let mut buffer = kwil_core_text::Buffer::empty();
        buffer.insert(0, text.as_bytes()).unwrap();
        buffer.snapshot()
    }

    #[test]
    fn a_result_is_found_again_near_its_old_line_by_its_text() {
        let whole = |text: &Snapshot, line, found| nearest(text, line, found, true);
        let text = snapshot("new\nnew\none\r\nneedle first\nthree\nneedle second\n");
        assert_eq!(whole(&text, 2, "needle first"), Some(4), "moved down by two lines above it");
        assert_eq!(whole(&text, 4, "needle second"), Some(6));
        assert_eq!(whole(&text, 9, "one"), Some(3), "lines were removed above it");
        assert_eq!(whole(&text, 6, "new"), Some(2), "the first lines are in reach too");
        assert_eq!(whole(&text, 4, "needle first"), Some(4));
        assert_eq!(whole(&text, 4, "needle"), None, "a longer line is another one");
        assert_eq!(nearest(&text, 1, "needle s", false), Some(6), "only a part of the line is known");
        assert_eq!(whole(&snapshot(""), 7, "x"), None);
        let same = snapshot("needle\nx\nx\nx\nneedle\nx\nneedle");
        assert_eq!([2, 3, 4, 6, 7].map(|line| whole(&same, line, "needle").unwrap()), [1, 5, 5, 7, 7], "the nearest");
        assert_eq!(whole(&snapshot("a\rneedle\rb"), 3, "needle"), Some(2), "old Mac line endings count as well");
        // The search around the old place ends, by lines and by bytes.
        let far = snapshot(&format!("{}needle", "x\n".repeat(LINES + 10)));
        assert_eq!((whole(&far, 1, "needle"), whole(&far, 20, "needle")), (None, Some(LINES as u64 + 11)));
        let wide = snapshot(&format!("needle\n{}needle\n", format!("{}\n", "x".repeat(1000)).repeat(2 * LINES)));
        assert_eq!(whole(&wide, LINES as u64, "needle"), None);
        // Cut off by the reach, the end of a longer line is not taken for a whole one.
        let cut = snapshot(&format!("{}needle\n{}\n", "y".repeat(100), "x".repeat(BYTES as usize - 8)));
        assert_eq!(whole(&cut, 3, "needle"), None);
    }

    #[test]
    fn a_result_is_compared_as_the_document_shows_it() {
        let text = |bytes: &[u8], whole, encoding| ResultText::new(bytes, whole).text(encoding);
        let latin = Encoding::for_label("windows-1252").unwrap();
        let japanese = Encoding::for_label("shift_jis").unwrap();
        assert_eq!(text(b"\xef\xbb\xbfneedle", true, Encoding::UTF8).as_deref(), Some("needle"), "no byte order mark");
        assert_eq!(text(b"caf\xe9", true, latin).as_deref(), Some("café"));
        assert_eq!(text(b"\x93\xfa\x96\x7b", true, japanese).as_deref(), Some("日本"));
        assert_eq!(text("é 日本".as_bytes(), true, Encoding::UTF16_LE).as_deref(), Some("é 日本"), "decoded already");
        // A preview may end inside a character. In other encodings it may also
        // begin inside one, which nothing shows.
        assert_eq!(text(&"needle é".as_bytes()[..8], false, Encoding::UTF8).as_deref(), Some("needle "));
        assert_eq!(text(b"\xfa\x96\x7b", false, japanese), None);
        assert_eq!(text(b"plain", false, japanese).as_deref(), Some("plain"));
        assert_eq!(text(b"caf\xe9", true, Encoding::UTF8), None, "not text in this encoding");
    }

    /// Run in an optimised build: `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures how long opening a result keeps the input waiting"]
    fn measure_a_result_that_is_gone() {
        let long = |text: &str| format!("{}\n", text.repeat(30_000)).repeat(300);
        for (what, text, found, whole) in [
            ("1,000 lines", "    let value = compute(\"words\");\n".repeat(1_000), "gone".to_owned(), true),
            ("600,000 lines", "    let value = compute(\"words\");\n".repeat(600_000), "gone".to_owned(), true),
            ("lines of 60 KB", long("ab"), format!("{}x", "ab".repeat(255)), false),
            ("one letter", long("aa"), format!("{}x", "a".repeat(511)), false),
            ("empty lines", "\n".repeat(3_000_000), "gone".to_owned(), true),
        ] {
            let path = std::env::temp_dir().join(format!("kwil-search-open-{}", std::process::id()));
            std::fs::write(&path, text).unwrap();
            let mut buffer = kwil_core_text::Buffer::from_file(kwil_core_text::TextFile::open(&path).unwrap()).unwrap();
            for at in 0..200 {
                buffer.insert(at * (buffer.len() / 200), b"-").unwrap();
            }
            let snapshot = buffer.snapshot();
            // The first round also brings the file into memory.
            for round in ["first", "again"] {
                let start = std::time::Instant::now();
                assert_eq!(nearest(&snapshot, snapshot.line_count() / 2, &found, whole), None);
                println!("{what}, {round}: {:?}", start.elapsed());
            }
            drop((snapshot, buffer));
            let _ = std::fs::remove_file(path);
        }
    }
}
