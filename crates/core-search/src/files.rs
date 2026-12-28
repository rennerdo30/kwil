use crate::search::invalid;
use crate::{Cancellation, Options};
use globset::{Glob, GlobSet, GlobSetBuilder};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use ignore::{WalkBuilder, WalkState};
use std::io::{self, BufRead, BufReader, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

/// Leave at least half of the logical CPUs for editing, with at most 4 workers.
pub fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4))
}

#[derive(Clone, Debug)]
pub struct FileSearch {
    pub root: PathBuf,
    pub expression: String,
    pub literal: bool,
    pub options: Options,
    /// Root-relative glob syntax; exclusions win, and includes never override
    /// .gitignore. Hidden files retain ignore's default exclusion behavior.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub workers: usize,
    pub max_line_bytes: usize,
    pub max_match_ranges: usize,
    /// grep-searcher's per-worker line buffer limit. Oversized lines produce an
    /// Error event, not a file-sized allocation. Affects find-in-files only.
    pub heap_limit: usize,
}
impl FileSearch {
    pub fn new(root: PathBuf, expression: String) -> Self {
        Self {
            root,
            expression,
            literal: false,
            options: Options::default(),
            include: Vec::new(),
            exclude: Vec::new(),
            workers: worker_count(),
            max_line_bytes: 512,
            max_match_ranges: 256,
            heap_limit: 2 << 20,
        }
    }
}

#[derive(Debug)]
pub struct FileHit {
    pub path: PathBuf,
    pub line_number: u64,
    pub line_offset: u64,
    /// Preview without CR, LF or CRLF terminators, truncated to the byte cap.
    /// UTF-16 BOM files are decoded to UTF-8 here; other files retain raw bytes.
    pub line: Vec<u8>,
    /// Where the preview starts, in the units of `match_ranges`. Above zero
    /// when the first match lies beyond the byte cap.
    pub preview_offset: usize,
    pub line_truncated: bool,
    /// Original-file byte ranges relative to line_offset, including CR in CRLF
    /// and hits beyond the preview. LF separates records and cannot be matched.
    /// For UTF-16, a byte-mode regex splitting a decoded scalar covers that
    /// scalar's original code units; preview indices and these ranges differ.
    pub match_ranges: Vec<Range<usize>>,
    pub ranges_truncated: bool,
    /// The preview was decoded from UTF-16; `match_ranges` count its bytes.
    pub utf16: bool,
}
impl FileHit {
    /// The first `limit` matches as byte ranges of the preview, for highlighting.
    pub fn preview_ranges(&self, limit: usize) -> Vec<Range<usize>> {
        let text = String::from_utf8_lossy(&self.line);
        let byte = |offset: usize| {
            let offset = offset.saturating_sub(self.preview_offset);
            let mut units = 0;
            let at = if self.utf16 {
                text.char_indices()
                    .find(|(_, c)| {
                        let start = units;
                        units += 2 * c.len_utf16();
                        start >= offset
                    })
                    .map_or(self.line.len(), |(at, _)| at)
            } else {
                offset
            };
            at.min(self.line.len())
        };
        self.match_ranges.iter().take(limit).map(|range| byte(range.start)..byte(range.end)).collect()
    }
}
#[derive(Debug)]
pub enum FileEvent {
    Hit(FileHit),
    Error { path: PathBuf, message: String },
}

#[derive(Debug, Default)]
pub struct FileSearchSummary {
    pub files: u64,
    pub matching_lines: u64,
    pub errors: u64,
    pub cancelled: bool,
    pub workers: usize,
    /// Files of the first `ORDERED_RESULTS` results sorted by path, as indexes
    /// into the order in which they first appeared. Only the worker fills it.
    pub order: Vec<u32>,
}
/// Results whose files the worker sorts, so that a list never does it itself.
pub const ORDERED_RESULTS: usize = 10_000;

/// Run on a frontend-owned worker, consuming a bounded sync_channel. Results
/// preserve order within each file; different files may interleave. Dropping
/// the receiver stops all workers. Cancellation also stops a blocked producer
/// within a 5 ms backpressure retry, without a UI polling timer.
pub fn find_in_files(
    options: &FileSearch,
    cancel: &Cancellation,
    output: SyncSender<FileEvent>,
) -> io::Result<FileSearchSummary> {
    if options.workers == 0
        || options.max_line_bytes > 1 << 20
        || options.max_match_ranges == 0
        || options.max_match_ranges > 65536
        || !(1 << 16..=8 << 20).contains(&options.heap_limit)
    {
        return Err(invalid("invalid file-search worker or memory limits"));
    }
    let mut builder = RegexMatcherBuilder::new();
    builder
        .case_insensitive(options.options.case_insensitive)
        .word(options.options.whole_word)
        .fixed_strings(options.literal)
        .crlf(true)
        .line_terminator(Some(b'\n'));
    let matcher = builder.build(&options.expression).map_err(invalid)?;
    let include = globs(&options.include)?;
    let exclude = globs(&options.exclude)?;
    let workers = options.workers.min(worker_count());
    let files = AtomicU64::new(0);
    let hits = AtomicU64::new(0);
    let errors = AtomicU64::new(0);
    let disconnected = AtomicBool::new(false);
    let mut walk = WalkBuilder::new(&options.root);
    // Useful outside a repository too; .gitignore remains effective in temp
    // trees, while parent/global excludes still follow ignore's normal policy.
    walk.require_git(false).threads(workers).follow_links(false);
    walk.build_parallel().run(|| {
        let (files, hits, errors, disconnected, output, include, exclude) =
            (&files, &hits, &errors, &disconnected, &output, &include, &exclude);
        let matcher = matcher.clone();
        Box::new(move |entry| {
            if cancel.load(Ordering::Relaxed) || disconnected.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    errors.fetch_add(1, Ordering::Relaxed);
                    send(
                        output,
                        FileEvent::Error { path: options.root.clone(), message: e.to_string() },
                        cancel,
                        disconnected,
                    );
                    return WalkState::Continue;
                }
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            let relative = entry.path().strip_prefix(&options.root).unwrap_or(entry.path());
            if (!options.include.is_empty() && !include.is_match(relative)) || exclude.is_match(relative) {
                return WalkState::Continue;
            }
            files.fetch_add(1, Ordering::Relaxed);
            let mut sink =
                FileSink { matcher: &matcher, path: entry.path(), options, output, cancel, disconnected, hits };
            let result = std::fs::File::open(entry.path()).and_then(|file| {
                let mut reader = BufReader::new(CancelReader { file, cancel, disconnected });
                let prefix = reader.fill_buf()?;
                let little = match prefix.get(..2) {
                    Some([0xff, 0xfe]) => Some(true),
                    Some([0xfe, 0xff]) => Some(false),
                    _ => None,
                };
                if let Some(little) = little {
                    reader.consume(2);
                    search_utf16(reader, little, &mut sink)
                } else {
                    search_bytes(reader, &mut sink)
                }
            });
            if let Err(e) = result {
                if cancel.load(Ordering::Relaxed) || disconnected.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                errors.fetch_add(1, Ordering::Relaxed);
                send(
                    output,
                    FileEvent::Error { path: entry.path().to_owned(), message: e.to_string() },
                    cancel,
                    disconnected,
                );
            }
            WalkState::Continue
        })
    });
    Ok(FileSearchSummary {
        order: Vec::new(),
        files: files.load(Ordering::Relaxed),
        matching_lines: hits.load(Ordering::Relaxed),
        errors: errors.load(Ordering::Relaxed),
        cancelled: cancel.load(Ordering::Relaxed) || disconnected.load(Ordering::Relaxed),
        workers,
    })
}

struct CancelReader<'a> {
    file: std::fs::File,
    cancel: &'a Cancellation,
    disconnected: &'a AtomicBool,
}
impl Read for CancelReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) || self.disconnected.load(Ordering::Relaxed) {
            return Err(io::Error::other("search cancelled"));
        }
        self.file.read(buf)
    }
}

pub(crate) fn globs(patterns: &[String]) -> io::Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).map_err(invalid)?);
    }
    builder.build().map_err(invalid)
}

fn send(
    output: &SyncSender<FileEvent>,
    mut event: FileEvent,
    cancel: &Cancellation,
    disconnected: &AtomicBool,
) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) || disconnected.load(Ordering::Relaxed) {
            return false;
        }
        match output.try_send(event) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => {
                disconnected.store(true, Ordering::Relaxed);
                return false;
            }
            Err(TrySendError::Full(e)) => {
                event = e;
                std::thread::park_timeout(Duration::from_millis(5));
            }
        }
    }
}

struct FileSink<'a> {
    matcher: &'a RegexMatcher,
    path: &'a Path,
    options: &'a FileSearch,
    output: &'a SyncSender<FileEvent>,
    cancel: &'a Cancellation,
    disconnected: &'a AtomicBool,
    hits: &'a AtomicU64,
}
impl FileSink<'_> {
    fn line(&mut self, bytes: &[u8], line_number: u64, line_offset: u64, utf16: bool) -> io::Result<bool> {
        // Match against the original record, preserving its CR. Only the preview
        // loses the CR, LF or CRLF terminator.
        let preview = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let preview = preview.strip_suffix(b"\r").unwrap_or(preview);
        let mut ranges = Vec::new();
        let mut first = None;
        let mut ranges_truncated = false;
        let text = if utf16 { std::str::from_utf8(bytes).map_err(invalid)? } else { "" };
        let mut offsets = Utf16Offsets { text, decoded: 0, original: 0 };
        self.matcher
            .find_iter(bytes, |m| {
                if ranges.len() == self.options.max_match_ranges {
                    ranges_truncated = true;
                    return false;
                }
                let range =
                    if utf16 { offsets.at(m.start(), false)..offsets.at(m.end(), true) } else { m.start()..m.end() };
                first.get_or_insert((m.start(), m.end(), range.start));
                ranges.push(range);
                true
            })
            .map_err(invalid)?;
        let Some((start, end, original)) = first else { return Ok(true) };
        let limit = self.options.max_line_bytes;
        let from = preview_start(preview, start..end, limit);
        let line = &preview[from..preview.len().min(from + limit)];
        // The bytes between the preview's start and the match, as in the file.
        let before = if utf16 {
            let whole = text[from..].char_indices().take_while(|(at, c)| from + at + c.len_utf8() <= start);
            whole.map(|(_, c)| 2 * c.len_utf16()).sum()
        } else {
            start - from
        };
        let hit = FileHit {
            path: self.path.to_owned(),
            line_number,
            line_offset,
            line: line.to_vec(),
            preview_offset: if from == 0 { 0 } else { original - before },
            line_truncated: preview.len() > limit,
            match_ranges: ranges,
            ranges_truncated,
            utf16,
        };
        if send(self.output, FileEvent::Hit(hit), self.cancel, self.disconnected) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// Where a preview of `limit` bytes starts, so that it shows the first match
/// with some text before it. Zero as long as the match fits without moving.
fn preview_start(line: &[u8], first: Range<usize>, limit: usize) -> usize {
    let lead = limit / 4;
    if first.end <= limit || first.start <= lead {
        return 0;
    }
    let start = (first.start - lead).min(line.len().saturating_sub(limit));
    // Not inside a UTF-8 character; other encodings are cut anywhere.
    (start.saturating_sub(3)..=start)
        .rev()
        .find(|at| line.get(*at).is_none_or(|byte| byte & 0xc0 != 0x80))
        .unwrap_or(start)
}

// Walk each decoded line once while translating ordered match boundaries back
// to original UTF-16 code units. No file-sized offset map is retained.
struct Utf16Offsets<'a> {
    text: &'a str,
    decoded: usize,
    original: usize,
}
impl Utf16Offsets<'_> {
    fn at(&mut self, offset: usize, round_up: bool) -> usize {
        while self.decoded < offset {
            // UTF-16 decoding below always produces valid UTF-8, including a
            // replacement scalar for each unpaired surrogate.
            let c = self.text[self.decoded..].chars().next().unwrap();
            let next = self.decoded + c.len_utf8();
            if next > offset {
                return self.original + if round_up { c.len_utf16() * 2 } else { 0 };
            }
            self.decoded = next;
            self.original += c.len_utf16() * 2;
        }
        self.original
    }
}

fn search_utf16(mut reader: impl Read, little: bool, sink: &mut FileSink<'_>) -> io::Result<()> {
    // Keep raw units and decoded bytes under the same per-worker heap budget.
    // Worst case is 2 bytes/unit plus 3 UTF-8 bytes/unit. Fixed-capacity buffers
    // avoid geometric Vec growth beyond that budget. A long line is an error.
    let cap = sink.options.heap_limit / 8;
    let mut units = Vec::with_capacity(cap);
    let mut decoded = String::with_capacity(cap * 3);
    let mut offset = 2;
    let mut line_number = 1;
    let mut cr = false;
    loop {
        if sink.cancel.load(Ordering::Relaxed) || sink.disconnected.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut raw = [0; 2];
        let n = reader.read(&mut raw[..1])?;
        if n == 0 && units.is_empty() {
            return Ok(());
        }
        let eof = n == 0;
        if !eof {
            reader.read_exact(&mut raw[1..])?;
            let unit = if little { u16::from_le_bytes(raw) } else { u16::from_be_bytes(raw) };
            if cr && unit != 10 {
                decoded.clear();
                for scalar in char::decode_utf16(units.iter().copied()) {
                    decoded.push(scalar.unwrap_or(char::REPLACEMENT_CHARACTER));
                }
                if !sink.line(decoded.as_bytes(), line_number, offset, true)? {
                    return Ok(());
                }
                offset += units.len() as u64 * 2;
                line_number += 1;
                units.clear();
            }
            if units.len() == cap {
                return Err(io::Error::other("UTF-16 line exceeds file-search heap limit"));
            }
            cr = unit == 13;
            units.push(unit);
        }
        if eof || units.last() == Some(&10) {
            decoded.clear();
            for scalar in char::decode_utf16(units.iter().copied()) {
                decoded.push(scalar.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            if !sink.line(decoded.as_bytes(), line_number, offset, true)? {
                return Ok(());
            }
            offset += units.len() as u64 * 2;
            line_number += 1;
            units.clear();
            if eof {
                return Ok(());
            }
        }
    }
}

/// Retain at most the configured line budget; delimiters are recognized across
/// reader blocks without normalizing the original byte offsets or CR bytes.
fn search_bytes(mut reader: impl BufRead, sink: &mut FileSink<'_>) -> io::Result<()> {
    let mut line = Vec::with_capacity(sink.options.heap_limit);
    let mut offset = 0;
    let mut line_start = 0;
    let mut number = 1;
    let mut cr = false;
    loop {
        if sink.cancel.load(Ordering::Relaxed) || sink.disconnected.load(Ordering::Relaxed) {
            return Ok(());
        }
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            if !line.is_empty() {
                sink.line(&line, number, line_start, false)?;
            }
            return Ok(());
        }
        let mut used = 0;
        while used < bytes.len() {
            if cr {
                if bytes[used] == b'\n' {
                    if line.len() == sink.options.heap_limit {
                        return Err(io::Error::other("line exceeds file-search heap limit"));
                    }
                    line.push(b'\n');
                    used += 1;
                    offset += 1;
                }
                if !sink.line(&line, number, line_start, false)? {
                    return Ok(());
                }
                line.clear();
                number += 1;
                line_start = offset;
                cr = false;
                if used == bytes.len() {
                    break;
                }
            }
            let rest = &bytes[used..];
            let take = memchr::memchr2(b'\r', b'\n', rest).map_or(rest.len(), |at| at + 1);
            let part = &rest[..take];
            if memchr::memchr(0, part).is_some() {
                return Ok(());
            }
            if take > sink.options.heap_limit - line.len() {
                return Err(io::Error::other("line exceeds file-search heap limit"));
            }
            line.extend_from_slice(part);
            used += take;
            offset += take as u64;
            cr = part.last() == Some(&b'\r');
            if part.last() == Some(&b'\n') {
                if !sink.line(&line, number, line_start, false)? {
                    return Ok(());
                }
                line.clear();
                number += 1;
                line_start = offset;
            }
        }
        reader.consume(used);
    }
}
