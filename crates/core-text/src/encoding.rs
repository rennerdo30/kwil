//! Bounded encoding detection, viewport decode and byte-preserving streaming saves.
//!
//! All positions are **original byte offsets**, including the BOM. Added pieces
//! contain UTF-8. Never use the byte-oriented `Snapshot` line metrics for UTF-16/32:
//! `DecodeIndex` counts LF/CR code units (and CRLF as one break), with line rank
//! and the current line start at decoder checkpoints every 64 KiB. Build it on a worker and wake
//! the frontend with `index_in_background`'s callback. No UI timer is needed.
//!
//! A viewport has an explicit 1 MiB source-byte cap, including alignment. Larger
//! work uses the streaming save/transform APIs. Index memory is sparse; neither
//! indexing nor saving retains decoded text. TextFile's mapped-read contract,
//! including its external-truncation caveat, also applies here.
//!
//! ISO-2022-JP stores its active charset at sparse complete-character
//! checkpoints. Malformed stateful input falls back to lossless opaque bytes.
//! UTF-32 LE/BE use the same bounded
//! codec, backing and provenance contracts; no encoding replays the whole file.

use crate::index_memory::{INDEX_MEMORY_BYTES, IndexMemory, IndexVec};
use crate::{IndexProgress, ReadError, Snapshot, SourceChunk, TextFile};
use encoding_rs::{DecoderResult, EncoderResult};
use std::borrow::Cow;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

mod codec;
pub(crate) mod iso2022;
mod iso_file;
pub(crate) use codec::{Decoder, Encoder};

#[cfg(test)]
#[path = "encoding_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "encoding/utf32_tests.rs"]
pub(crate) mod utf32_tests;

#[path = "encoded_snapshot.rs"]
mod snapshot_save;
pub use snapshot_save::{
    validate_snapshot_save, validate_snapshot_save_cancellable, write_snapshot, write_snapshot_cancellable,
};

const SAMPLE: usize = 64 << 10;
const STRIDE: usize = 64 << 10;
const SCRATCH: usize = 16 << 10;
/// Free space a decoder wants at the end of its output.
const SCRATCH_MARGIN: usize = 16;
pub const MAX_VIEWPORT_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding(Codec);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Rs(&'static encoding_rs::Encoding),
    Utf32Le,
    Utf32Be,
}

impl Encoding {
    pub const ISO2022_JP: Self = Self(Codec::Rs(encoding_rs::ISO_2022_JP));
    pub const UTF8: Self = Self(Codec::Rs(encoding_rs::UTF_8));
    pub const UTF16_LE: Self = Self(Codec::Rs(encoding_rs::UTF_16LE));
    pub const UTF16_BE: Self = Self(Codec::Rs(encoding_rs::UTF_16BE));
    pub const UTF32_LE: Self = Self(Codec::Utf32Le);
    pub const UTF32_BE: Self = Self(Codec::Utf32Be);

    /// WHATWG labels, including Windows-1252, Shift_JIS, EUC-JP, GB18030,
    /// GBK, Big5, KOI8-R and checkpointed ISO-2022-JP.
    pub fn for_label(label: &str) -> Result<Self, EncodingError> {
        let trimmed = label.trim_matches(&['\t', '\n', '\x0c', '\r', ' '][..]);
        if trimmed.eq_ignore_ascii_case("utf-32le") {
            return Ok(Self::UTF32_LE);
        }
        if trimmed.eq_ignore_ascii_case("utf-32be") {
            return Ok(Self::UTF32_BE);
        }
        let encoding = encoding_rs::Encoding::for_label_no_replacement(label.as_bytes())
            .ok_or_else(|| EncodingError::UnsupportedEncoding(label.to_owned()))?;
        Self::checked(encoding)
    }

    fn checked(encoding: &'static encoding_rs::Encoding) -> Result<Self, EncodingError> {
        if encoding == encoding_rs::REPLACEMENT {
            Err(EncodingError::UnsupportedEncoding(encoding.name().to_owned()))
        } else {
            Ok(Self(Codec::Rs(encoding)))
        }
    }

    pub fn name(self) -> &'static str {
        match self.0 {
            Codec::Rs(encoding) => encoding.name(),
            Codec::Utf32Le => "UTF-32LE",
            Codec::Utf32Be => "UTF-32BE",
        }
    }

    /// One line of a file as text, to compare it with a decoded document. None
    /// when the bytes are not text in this encoding.
    pub fn decode_line(self, line: &[u8]) -> Option<String> {
        // No encoding needs more than three bytes of UTF-8 for one of its own.
        let mut text = vec![0; 3 * line.len() + SCRATCH_MARGIN];
        let (result, _, written) = Decoder::new(self).decode_to_utf8_without_replacement(line, &mut text, true);
        text.truncate(written);
        matches!(result, encoding_rs::DecoderResult::InputEmpty).then(|| String::from_utf8(text).ok()).flatten()
    }

    pub(crate) fn iso2022(self) -> bool {
        self == Self::ISO2022_JP
    }

    fn utf16(self) -> bool {
        self == Self::UTF16_LE || self == Self::UTF16_BE
    }

    /// The canonical BOM, or an empty slice for encodings without one.
    /// Interpretation decides whether an initial BOM is metadata or text.
    pub fn bom_bytes(self) -> &'static [u8] {
        if self == Self::UTF8 {
            b"\xef\xbb\xbf"
        } else if self == Self::UTF16_LE {
            b"\xff\xfe"
        } else if self == Self::UTF16_BE {
            b"\xfe\xff"
        } else if self == Self::UTF32_LE {
            b"\xff\xfe\0\0"
        } else if self == Self::UTF32_BE {
            b"\0\0\xfe\xff"
        } else {
            b""
        }
    }

    pub(crate) fn fixed_width(self) -> usize {
        if self.utf16() {
            2
        } else if self.utf32() {
            4
        } else {
            1
        }
    }

    fn utf32(self) -> bool {
        matches!(self.0, Codec::Utf32Le | Codec::Utf32Be)
    }

    pub(crate) fn ascii_compatible(self) -> bool {
        self.fixed_width() == 1 && !self.iso2022()
    }

    pub(crate) fn unit(self, bytes: &[u8], at: usize) -> Option<u32> {
        let width = self.fixed_width();
        let unit = bytes.get(at..at.checked_add(width)?)?;
        Some(match width {
            4 if self == Self::UTF32_LE => u32::from_le_bytes(unit.try_into().unwrap()),
            4 => u32::from_be_bytes(unit.try_into().unwrap()),
            2 if self == Self::UTF16_LE => u16::from_le_bytes(unit.try_into().unwrap()) as u32,
            2 => u16::from_be_bytes(unit.try_into().unwrap()) as u32,
            _ => unit[0] as u32,
        })
    }

    /// Whether a file in this encoding can hold `character`.
    pub fn can_encode(self, character: char) -> bool {
        if self == Self::UTF8 || self.fixed_width() > 1 {
            return true;
        }
        let (mut text, mut scratch) = ([0; 4], [0; 32]);
        let text = character.encode_utf8(&mut text);
        let (result, read, _) = self.encoder().encode_from_utf8_without_replacement(text, &mut scratch, true);
        matches!(result, encoding_rs::EncoderResult::InputEmpty) && read == text.len()
    }

    pub(crate) fn decoder(self) -> Decoder {
        Decoder::new(self)
    }

    pub(crate) fn encoder(self) -> Encoder {
        Encoder::new(self)
    }

    fn is_single_byte(self) -> bool {
        matches!(self.0, Codec::Rs(encoding) if encoding.is_single_byte())
    }
}

#[derive(Debug)]
pub enum EncodingError {
    Read(ReadError),
    Io(io::Error),
    UnsupportedEncoding(String),
    InvalidRange,
    ViewportTooLarge,
    IndexNotReady,
    WrongSource,
    SplitCharacter(u64),
    InvalidUtf8,
    MalformedSource,
    Cancelled,
    Unmappable { character: char, encoding: &'static str },
}

impl std::fmt::Display for EncodingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
            Self::UnsupportedEncoding(name) => write!(f, "unsupported encoding: {name}"),
            Self::InvalidRange => f.write_str("byte range outside source"),
            Self::ViewportTooLarge => f.write_str("viewport exceeds 1 MiB; request a column range or stream"),
            Self::IndexNotReady => f.write_str("encoding index is not ready"),
            Self::WrongSource => f.write_str("snapshot contains a different original file"),
            Self::SplitCharacter(at) => write!(f, "edit splits an encoded character at byte {at}"),
            Self::InvalidUtf8 => f.write_str("added text is not valid UTF-8"),
            Self::MalformedSource => {
                f.write_str("conversion contains malformed source bytes; reinterpret or repair first")
            }
            Self::Cancelled => f.write_str("snapshot save cancelled"),
            Self::Unmappable { character, encoding } => write!(f, "{character:?} cannot be saved as {encoding}"),
        }
    }
}

impl std::error::Error for EncodingError {}
impl From<ReadError> for EncodingError {
    fn from(e: ReadError) -> Self {
        Self::Read(e)
    }
}
impl From<io::Error> for EncodingError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
    Cr,
}
impl LineEnding {
    pub fn text(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndingStyle {
    None,
    Uniform(LineEnding),
    Mixed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndingCounts {
    pub lf: u64,
    pub crlf: u64,
    pub cr: u64,
}
impl EndingCounts {
    pub fn style(self) -> EndingStyle {
        match (self.lf > 0, self.crlf > 0, self.cr > 0) {
            (false, false, false) => EndingStyle::None,
            (true, false, false) => EndingStyle::Uniform(LineEnding::Lf),
            (false, true, false) => EndingStyle::Uniform(LineEnding::CrLf),
            (false, false, true) => EndingStyle::Uniform(LineEnding::Cr),
            _ => EndingStyle::Mixed,
        }
    }

    fn record(&mut self, ending: LineEnding) {
        match ending {
            LineEnding::Lf => self.lf += 1,
            LineEnding::CrLf => self.crlf += 1,
            LineEnding::Cr => self.cr += 1,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Detection {
    pub encoding: Encoding,
    pub bom_len: usize,
    pub endings: EndingCounts,
    /// This describes the samples only, never validation of the whole file.
    pub sample_is_utf8: bool,
    pub sampled_bytes: usize,
}

/// Only first/last <=64 KiB are examined. Detection is a heuristic; reinterpret
/// is the authoritative user override. Incomplete UTF-8 at artificial sample
/// edges is excluded from validation, not mistaken for a legacy encoding.
pub fn detect(file: &TextFile) -> Result<Detection, EncodingError> {
    detect_file(file, None)
}

fn detect_file(file: &TextFile, chosen: Option<Encoding>) -> Result<Detection, EncodingError> {
    if file.len() <= (2 * SAMPLE) as u64 {
        return detect_bytes(&file.read_range(0..file.len())?, chosen);
    }
    let mut bytes = file.read_range(0..SAMPLE as u64)?.into_owned();
    // Keep the last sample's code-unit parity and artificial edge semantics.
    bytes.resize(bytes.len() + (file.len() % 4) as usize, 0);
    bytes.extend_from_slice(&file.read_range(file.len() - SAMPLE as u64..file.len())?);
    detect_bytes(&bytes, chosen)
}

fn samples(bytes: &[u8]) -> [Range<usize>; 2] {
    let end = bytes.len().min(SAMPLE);
    [0..end, end.max(bytes.len().saturating_sub(SAMPLE))..bytes.len()]
}

fn sample_utf8(bytes: &[u8], range: Range<usize>) -> bool {
    let mut start = range.start;
    let mut end = range.end;
    if start > 0 {
        while start < end && start < range.start + 3 && bytes[start] & 0xc0 == 0x80 {
            start += 1;
        }
    }
    if end < bytes.len() {
        let tail = &bytes[start..end];
        if let Err(e) = std::str::from_utf8(tail)
            && e.error_len().is_none()
        {
            end = start + e.valid_up_to();
        }
    }
    simdutf8::basic::from_utf8(&bytes[start..end]).is_ok()
}

fn detect_bytes(bytes: &[u8], chosen: Option<Encoding>) -> Result<Detection, EncodingError> {
    let ranges = samples(bytes);
    let sample_is_utf8 = ranges.iter().all(|r| sample_utf8(bytes, r.clone()));
    let bom = if bytes.starts_with(Encoding::UTF32_LE.bom_bytes()) {
        Some(Encoding::UTF32_LE)
    } else if bytes.starts_with(Encoding::UTF32_BE.bom_bytes()) {
        Some(Encoding::UTF32_BE)
    } else {
        encoding_rs::Encoding::for_bom(bytes).map(|(encoding, _)| Encoding(Codec::Rs(encoding)))
    };
    let encoding = if let Some(chosen) = chosen {
        chosen
    } else if let Some(encoding) = bom {
        encoding
    } else if looks_utf16(bytes, &ranges, true) {
        Encoding::UTF16_LE
    } else if looks_utf16(bytes, &ranges, false) {
        Encoding::UTF16_BE
    } else if ranges
        .iter()
        .any(|r| bytes[r.clone()].windows(3).any(|s| matches!(s, b"\x1b$B" | b"\x1b$@" | b"\x1b(J" | b"\x1b(I")))
    {
        Encoding::ISO2022_JP
    } else if sample_is_utf8 && !ranges.iter().any(|range| memchr::memchr(0x1b, &bytes[range.clone()]).is_some()) {
        Encoding::UTF8
    } else {
        let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
        // Samples are discontiguous: do not let a pending multibyte lead byte
        // in the first sample consume an unrelated byte in the last sample.
        for range in &ranges {
            detector.feed(&bytes[range.clone()], false);
            if range.end < bytes.len() {
                detector.feed(b"\n", false);
            }
        }
        detector.feed(b"", true);
        Encoding::checked(detector.guess(
            None,
            if sample_is_utf8 { chardetng::Utf8Detection::Allow } else { chardetng::Utf8Detection::Deny },
        ))?
    };
    // An explicit UTF-16 override of FF FE 00 00 still strips just two bytes.
    let marker = encoding.bom_bytes();
    let bom_len = if !marker.is_empty() && bytes.starts_with(marker) { marker.len() } else { 0 };
    let mut endings = EndingCounts::default();
    for range in &ranges {
        let width = encoding.fixed_width();
        let mut start = range.start.max(bom_len);
        start += (width - start % width) % width;
        let mut end = range.end - range.end % width;
        if start >= end {
            continue;
        }
        // Artificial sample edges are not real line endings. Do not peek
        // outside either bounded sample to resolve a clipped CRLF.
        let unit = |at| encoding.unit(bytes, at);
        if range.start > 0 && unit(start) == Some(10) {
            start += width;
        }
        if range.end < bytes.len() && unit(end - width) == Some(13) {
            end -= width;
        }
        if start < end {
            let sample = &bytes[start..end];
            for_breaks(sample, 0, sample.len(), encoding, |_, ending| endings.record(ending));
        }
    }
    Ok(Detection { encoding, bom_len, endings, sample_is_utf8, sampled_bytes: ranges.iter().map(|r| r.len()).sum() })
}

// Same alternating-NUL/printability criteria as TextFile::kind. Recognition
// lives here too because FileKind intentionally does not expose an encoding.
fn looks_utf16(bytes: &[u8], ranges: &[Range<usize>; 2], le: bool) -> bool {
    if !bytes.len().is_multiple_of(2) {
        return false;
    }
    let (mut total, mut high_nuls, mut low_nuls, mut printable) = (0, 0, 0, 0);
    for range in ranges {
        let start = range.start + range.start % 2;
        for pair in bytes[start..range.end.max(start)].as_chunks::<2>().0 {
            let (low, high) = if le { (pair[0], pair[1]) } else { (pair[1], pair[0]) };
            total += 1;
            high_nuls += usize::from(high == 0);
            low_nuls += usize::from(low == 0);
            let unit = u16::from_le_bytes([low, high]);
            printable += usize::from(char::from_u32(unit as u32).is_some_and(|c| !c.is_control() || c.is_whitespace()));
        }
    }
    total >= 4 && high_nuls * 2 >= total && low_nuls * 10 <= total && printable * 10 >= total * 9
}

/// Reports breaks whose *first* code unit is inside start..end. CRLF may end
/// just outside the range. LF belonging to an earlier CR is not counted twice.
fn for_breaks(bytes: &[u8], start: usize, end: usize, encoding: Encoding, mut emit: impl FnMut(usize, LineEnding)) {
    if start >= end {
        return;
    }
    let width = encoding.fixed_width();
    let unit = |at: usize| encoding.unit(bytes, at);
    let visit = |at: usize, emit: &mut dyn FnMut(usize, LineEnding)| match unit(at) {
        Some(13) => {
            if unit(at + width) == Some(10) {
                emit(at + width * 2, LineEnding::CrLf);
            } else {
                emit(at + width, LineEnding::Cr);
            }
        }
        Some(10) if at < width || unit(at - width) != Some(13) => emit(at + width, LineEnding::Lf),
        _ => {}
    };
    if width != 1 {
        for at in ((start + (width - start % width) % width)..end).step_by(width) {
            visit(at, &mut emit);
        }
    } else {
        for at in memchr::memchr2_iter(b'\r', b'\n', &bytes[start..end]) {
            visit(start + at, &mut emit);
        }
    }
}

/// UTF-8 text is borrowed directly. Invalid runs retain their raw bytes;
/// frontends render each byte as an escape marker (for example `\\xFF`).
#[derive(Debug, PartialEq, Eq)]
pub enum DisplaySegment<'a> {
    Text(Cow<'a, str>),
    Invalid(Cow<'a, [u8]>),
}

pub fn utf8_segments<'a>(mut bytes: &'a [u8], mut emit: impl FnMut(DisplaySegment<'a>)) {
    while !bytes.is_empty() {
        match simdutf8::compat::from_utf8(bytes) {
            Ok(text) => {
                emit(DisplaySegment::Text(Cow::Borrowed(text)));
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    emit(DisplaySegment::Text(Cow::Borrowed(std::str::from_utf8(&bytes[..valid]).unwrap())));
                }
                let invalid = error.error_len().unwrap_or(bytes.len() - valid);
                emit(DisplaySegment::Invalid(Cow::Borrowed(&bytes[valid..valid + invalid])));
                bytes = &bytes[valid + invalid..];
            }
        }
    }
}

#[derive(Debug)]
pub struct DecodedRange<'a> {
    /// Expanded by at most a character on either edge; never splits a scalar.
    pub source: Range<u64>,
    pub segments: Vec<DisplaySegment<'a>>,
    pub had_errors: bool,
}

#[derive(Debug)]
pub struct DecodeIndex {
    /// Restartable decoder states at original source byte offsets.
    checkpoints: Vec<Checkpoint>,
    line_count: u64,
    raw_mode: bool,
}

#[derive(Debug)]
struct Checkpoint {
    offset: u64,
    line: u64,
    line_start: u64,
    iso: iso2022::State,
}

impl DecodeIndex {
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }
    pub fn line_count(&self) -> u64 {
        self.line_count
    }
    pub fn allocated_bytes(&self) -> usize {
        self.checkpoints.capacity() * std::mem::size_of::<Checkpoint>()
    }
    fn before(&self, at: u64) -> usize {
        self.checkpoints[self.checkpoints.partition_point(|p| p.offset <= at).saturating_sub(1)].offset as usize
    }
}

struct SharedIndex {
    ready: OnceLock<DecodeIndex>,
    build: Mutex<()>,
    scanned: AtomicU64,
}

#[derive(Clone)]
pub struct EncodedFile {
    file: TextFile,
    detection: Detection,
    index: Arc<SharedIndex>,
}

impl EncodedFile {
    pub fn new(file: TextFile) -> Result<Self, EncodingError> {
        let detection = detect(&file)?;
        Ok(Self::with_detection(file, detection))
    }
    /// Explicit interpretation, including recovery when automatic detection
    /// refuses an ambiguous BOM or an unsupported detected encoding.
    pub fn new_with_encoding(file: TextFile, encoding: Encoding) -> Result<Self, EncodingError> {
        let detection = detect_file(&file, Some(encoding))?;
        Ok(Self::with_detection(file, detection))
    }
    fn with_detection(file: TextFile, detection: Detection) -> Self {
        Self {
            file,
            detection,
            index: Arc::new(SharedIndex { ready: OnceLock::new(), build: Mutex::new(()), scanned: AtomicU64::new(0) }),
        }
    }
    pub fn detection(&self) -> Detection {
        self.detection
    }
    pub fn file(&self) -> &TextFile {
        &self.file
    }
    /// Reinterpret original bytes, without editing them. Indexes are tied to
    /// the interpretation; previous clones keep their own interpretation.
    pub fn reinterpret(&self, encoding: Encoding) -> Result<Self, EncodingError> {
        Ok(Self::with_detection(self.file.clone(), detect_file(&self.file, Some(encoding))?))
    }
    pub fn index(&self) -> Option<&DecodeIndex> {
        self.index.ready.get()
    }
    pub fn progress(&self) -> IndexProgress {
        IndexProgress { scanned: self.index.scanned.load(Ordering::Relaxed), total: self.file.len() }
    }

    pub fn index_in_background(
        &self,
        done: impl FnOnce(Result<(), EncodingError>) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let this = self.clone();
        std::thread::spawn(move || done(this.build_index().map(|_| ())))
    }

    /// Worker entry point. The scratch buffer is 16 KiB, independent of input.
    pub fn build_index(&self) -> Result<&DecodeIndex, EncodingError> {
        self.build_index_with_memory_limit(INDEX_MEMORY_BYTES)
    }

    pub fn build_index_with_memory_limit(&self, limit: usize) -> Result<&DecodeIndex, EncodingError> {
        self.file.validate_source()?;
        if let Some(index) = self.index() {
            return Ok(index);
        }
        let _build = self.index.build.lock().map_err(|_| io::Error::other("encoding index lock poisoned"))?;
        if let Some(index) = self.index() {
            return Ok(index);
        }
        let encoding = self.detection.encoding;
        if encoding.iso2022() {
            self.index.scanned.store(0, Ordering::Relaxed);
            let index = self.build_iso_index(limit)?;
            self.index.scanned.store(self.file.len(), Ordering::Relaxed);
            let _ = self.index.ready.set(index);
            return Ok(self.index().unwrap());
        }
        self.index.scanned.store(0, Ordering::Relaxed);
        let mut decoder = encoding.decoder();
        let mut checkpoints = IndexVec::new(&IndexMemory::new(limit));
        checkpoints.push(Checkpoint {
            offset: self.detection.bom_len as u64,
            line: 0,
            line_start: self.detection.bom_len as u64,
            iso: iso2022::State::Ascii,
        })?;
        let mut line_count = 1;
        let mut line_start = self.detection.bom_len as u64;
        let mut offset = self.detection.bom_len as u64;
        while offset < self.file.len() {
            let width = encoding.fixed_width();
            let base = offset.saturating_sub(width as u64);
            let bytes = self.file.read_range(base..(offset + STRIDE as u64 + 8).min(self.file.len()))?;
            let at = (offset - base) as usize;
            let mut end = (at + STRIDE).min(bytes.len());
            if encoding.utf16() {
                end = utf16_boundary(&bytes, end, encoding);
            } else if encoding.utf32() {
                // Complete units are restartable even when malformed. Only the
                // real EOF may end with a 1..3 byte opaque tail.
                if end < bytes.len() {
                    end -= end % 4;
                }
            } else {
                discard(&mut decoder, &bytes[at..end]);
                // At most 3 continuation bytes for supported encodings. EOF
                // pending/malformed bytes need no following checkpoint.
                while end < bytes.len() && !decoder.is_neutral() {
                    discard(&mut decoder, &bytes[end..end + 1]);
                    end += 1;
                }
            }
            // Keep CRLF together in both the line and byte checkpoints.
            let width = encoding.fixed_width();
            let cr = end >= width && end.is_multiple_of(width) && encoding.unit(&bytes, end - width) == Some(13);
            if cr && end + width <= bytes.len() {
                let lf = encoding.unit(&bytes, end) == Some(10);
                if lf {
                    if width == 1 {
                        discard(&mut decoder, &bytes[end..end + width]);
                    }
                    end += width;
                }
            }
            for_breaks(&bytes, at, end, encoding, |offset, _| {
                line_count += 1;
                line_start = base + offset as u64;
            });
            offset = base + end as u64;
            if offset < self.file.len() {
                checkpoints.push(Checkpoint {
                    offset,
                    line: line_count - 1,
                    line_start,
                    iso: iso2022::State::Ascii,
                })?;
            }
            self.index.scanned.store(offset, Ordering::Relaxed);
        }
        self.file.validate_source()?;
        self.index.scanned.store(self.file.len(), Ordering::Relaxed);
        let _ = self.index.ready.set(DecodeIndex { checkpoints: checkpoints.into_vec(), line_count, raw_mode: false });
        Ok(self.index().unwrap())
    }

    pub fn line_start(&self, line: u64) -> Result<Option<u64>, EncodingError> {
        self.file.validate_source()?;
        let index = self.index().ok_or(EncodingError::IndexNotReady)?;
        if line >= index.line_count {
            return Ok(None);
        }
        let i = index.checkpoints.partition_point(|p| p.line <= line) - 1;
        let checkpoint = &index.checkpoints[i];
        let mut current = checkpoint.line;
        if current == line {
            return Ok(Some(checkpoint.line_start));
        }
        let mut found = None;
        // Rank checkpoints bound lookup to one 64 KiB region even when a
        // preceding line is gigabytes long;
        // no strings or per-line allocations even for a giant line.
        let mut start = checkpoint.offset as usize;
        while (start as u64) < self.file.len() && found.is_none() {
            let base = start.saturating_sub(self.detection.encoding.fixed_width());
            let bytes = self.file.read_range(base as u64..(start as u64 + STRIDE as u64 + 4).min(self.file.len()))?;
            let end = (start + STRIDE).min(self.file.len() as usize);
            for_breaks(&bytes, start - base, end - base, self.detection.encoding, |at, _| {
                current += 1;
                if current == line {
                    found = Some((base + at) as u64);
                }
            });
            start = end;
        }
        Ok(found)
    }

    /// Computes a capped viewport range from encoding-aware line starts.
    /// For giant lines use decode_range with the visible column byte range.
    pub fn decode_lines(&self, line: u64, count: usize) -> Result<Option<DecodedRange<'_>>, EncodingError> {
        let Some(start) = self.line_start(line)? else { return Ok(None) };
        if count == 0 {
            return self.decode_range(start..start).map(Some);
        }
        let end_line = line.checked_add(count as u64).ok_or(EncodingError::InvalidRange)?;
        let end = self.line_start(end_line)?.unwrap_or(self.file.len());
        self.decode_range(start..end).map(Some)
    }

    pub fn decode_range(&self, range: Range<u64>) -> Result<DecodedRange<'_>, EncodingError> {
        self.check_range(&range)?;
        if range.len_u64() > MAX_VIEWPORT_BYTES as u64 {
            return Err(EncodingError::ViewportTooLarge);
        }
        if self.detection.encoding.iso2022() {
            return self.decode_iso_range(range);
        }
        let start = (range.start as usize).max(self.detection.bom_len);
        let end = (range.end as usize).max(start);
        let base = self.alignment_base(start)?;
        let window_end = (end as u64 + 8).min(self.file.len());
        let bytes = if window_end - base as u64 <= crate::READ_CHUNK as u64 {
            self.file.read_range(base as u64..window_end)?
        } else {
            let mut bytes = vec![0; (window_end - base as u64) as usize];
            self.file.read_into(base as u64, &mut bytes)?;
            Cow::Owned(bytes)
        };
        let aligned =
            self.aligned(&bytes, start - base..end - base, if base == 0 { self.detection.bom_len } else { 0 })?;
        if aligned.len() > MAX_VIEWPORT_BYTES {
            return Err(EncodingError::ViewportTooLarge);
        }
        let source = (base + aligned.start) as u64..(base + aligned.end) as u64;
        let raw = &bytes[aligned.clone()];
        let mut segments = Vec::new();
        let had_errors;
        if self.detection.encoding == Encoding::UTF8 {
            had_errors = simdutf8::basic::from_utf8(raw).is_err();
            match &bytes {
                Cow::Borrowed(source) => {
                    let source = *source;
                    utf8_segments(&source[aligned], |segment| segments.push(segment));
                }
                Cow::Owned(_) => utf8_segments(raw, |segment| {
                    segments.push(match segment {
                        DisplaySegment::Text(text) => DisplaySegment::Text(Cow::Owned(text.into_owned())),
                        DisplaySegment::Invalid(bytes) => DisplaySegment::Invalid(Cow::Owned(bytes.into_owned())),
                    })
                }),
            }
        } else if self.detection.encoding.utf32() {
            let mut text = String::new();
            let mut at = 0;
            let mut errors = false;
            let mut decoder = self.detection.encoding.decoder();
            let mut scratch = [0; SCRATCH];
            loop {
                let (result, read, written) =
                    decoder.decode_to_utf8_without_replacement(&raw[at..], &mut scratch, true);
                at += read;
                text.push_str(std::str::from_utf8(&scratch[..written]).unwrap());
                match result {
                    DecoderResult::Malformed(length, after) => {
                        if !text.is_empty() {
                            segments.push(DisplaySegment::Text(Cow::Owned(std::mem::take(&mut text))));
                        }
                        let finish = at - after as usize;
                        segments
                            .push(DisplaySegment::Invalid(Cow::Owned(raw[finish - length as usize..finish].to_vec())));
                        errors = true;
                    }
                    DecoderResult::InputEmpty => break,
                    DecoderResult::OutputFull => {}
                }
            }
            if !text.is_empty() {
                segments.push(DisplaySegment::Text(Cow::Owned(text)));
            }
            had_errors = errors;
        } else {
            let Codec::Rs(codec) = self.detection.encoding.0 else { unreachable!() };
            let (text, errors) = codec.decode_without_bom_handling(raw);
            had_errors = errors;
            if !text.is_empty() {
                segments.push(DisplaySegment::Text(Cow::Owned(text.into_owned())));
            }
        }
        Ok(DecodedRange { source, segments, had_errors })
    }

    fn check_range(&self, range: &Range<u64>) -> Result<(), EncodingError> {
        if range.start > range.end || range.end > self.file.len() { Err(EncodingError::InvalidRange) } else { Ok(()) }
    }

    fn alignment_base(&self, start: usize) -> Result<usize, EncodingError> {
        let before = start.saturating_sub(8);
        if self.detection.encoding.fixed_width() > 1 {
            return Ok(before - before % self.detection.encoding.fixed_width());
        }
        if self.detection.encoding.is_single_byte() {
            return Ok(start);
        }
        if start <= STRIDE + self.detection.bom_len {
            Ok(0)
        } else {
            Ok(self.index().ok_or(EncodingError::IndexNotReady)?.before(before as u64))
        }
    }

    fn aligned(&self, bytes: &[u8], range: Range<usize>, bom_len: usize) -> Result<Range<usize>, EncodingError> {
        if range.is_empty() {
            return Ok(range);
        }
        let encoding = self.detection.encoding;
        if encoding.utf32() {
            let start = range.start - range.start % 4;
            let end = range.end.saturating_add((4 - range.end % 4) % 4).min(bytes.len());
            return Ok(start..end);
        }
        if encoding.utf16() {
            let mut start = range.start & !1;
            if matches!(encoding.unit(bytes, start), Some(0xdc00..=0xdfff))
                && start >= 2
                && matches!(encoding.unit(bytes, start - 2), Some(0xd800..=0xdbff))
            {
                start -= 2;
            }
            return Ok(start..utf16_boundary(bytes, range.end, encoding));
        }
        if encoding.is_single_byte() {
            return Ok(range);
        }
        let base = bom_len;
        let mut decoder = encoding.decoder();
        let prefix_end = base.max(range.start.saturating_sub(8));
        discard(&mut decoder, &bytes[base..prefix_end]);
        let mut last = base;
        if decoder.is_neutral() {
            last = prefix_end;
        }
        for at in prefix_end..range.start {
            discard(&mut decoder, &bytes[at..at + 1]);
            if decoder.is_neutral() {
                last = at + 1;
            }
        }
        discard(&mut decoder, &bytes[range.start..range.end]);
        let mut end = range.end;
        while end < bytes.len() && !decoder.is_neutral() {
            discard(&mut decoder, &bytes[end..end + 1]);
            end += 1;
        }
        Ok(last..end)
    }
}

trait RangeLength {
    fn len_u64(&self) -> u64;
}
impl RangeLength for Range<u64> {
    fn len_u64(&self) -> u64 {
        self.end - self.start
    }
}

fn utf16_boundary(bytes: &[u8], end: usize, encoding: Encoding) -> usize {
    let mut end = (end + end % 2).min(bytes.len());
    if end >= 2
        && matches!(encoding.unit(bytes, end - 2), Some(0xd800..=0xdbff))
        && matches!(encoding.unit(bytes, end), Some(0xdc00..=0xdfff))
    {
        end += 2;
    }
    end
}

fn discard(decoder: &mut Decoder, mut bytes: &[u8]) {
    let mut scratch = [0u8; SCRATCH];
    loop {
        let (result, read, _) = decoder.decode_to_utf8_without_replacement(bytes, &mut scratch, false);
        bytes = &bytes[read..];
        if result == DecoderResult::InputEmpty {
            break;
        }
    }
}

/// A lazy transformation plan. Keep it in the editor's undo transaction when
/// changing line endings; no file-sized edit list or decoded copy is created.
/// `None` preserves original line endings, including mixed styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavePlan {
    pub encoding: Encoding,
    pub bom: bool,
    pub line_ending: Option<LineEnding>,
}

impl SavePlan {
    pub fn convert_to(mut self, encoding: Encoding, bom: bool) -> Self {
        self.encoding = encoding;
        self.bom = bom;
        self
    }
    pub fn change_line_endings(mut self, ending: LineEnding) -> Self {
        self.line_ending = Some(ending);
        self
    }
}

/// One raw document-byte replacement. Replacement text is UTF-8 added text,
/// regardless of the original encoding. Offsets refer to the supplied snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEndingEdit {
    pub range: Range<u64>,
    pub replacement: &'static str,
}

struct EndingPlanner<F> {
    target: LineEnding,
    pending_cr: Option<Range<u64>>,
    emit: F,
}

impl<F: FnMut(LineEndingEdit) -> Result<(), EncodingError>> EndingPlanner<F> {
    fn emit(&mut self, range: Range<u64>, current: LineEnding) -> Result<(), EncodingError> {
        if self.target != current {
            (self.emit)(LineEndingEdit { range, replacement: self.target.text() })?;
        }
        Ok(())
    }
    fn flush_cr(&mut self) -> Result<(), EncodingError> {
        if let Some(range) = self.pending_cr.take() {
            self.emit(range, LineEnding::Cr)?;
        }
        Ok(())
    }
    fn newline(&mut self, range: Range<u64>, unit: u32) -> Result<(), EncodingError> {
        if let Some(cr) = self.pending_cr.take() {
            if unit == 10 && cr.end == range.start {
                return self.emit(cr.start..range.end, LineEnding::CrLf);
            }
            self.emit(cr, LineEnding::Cr)?;
        }
        if unit == 13 {
            self.pending_cr = Some(range);
        } else {
            self.emit(range, LineEnding::Lf)?;
        }
        Ok(())
    }
}

impl EncodedFile {
    /// Stream a line-ending transformation without retaining an edit list.
    /// Apply ascending edits with an accumulated byte delta inside one Buffer
    /// transaction, or spool and apply in reverse. Never change original bytes
    /// in place. The snapshot may contain original and UTF-8 added pieces.
    pub fn plan_line_ending_edits(
        &self,
        snapshot: &Snapshot,
        target: LineEnding,
        emit: impl FnMut(LineEndingEdit) -> Result<(), EncodingError>,
    ) -> Result<(), EncodingError> {
        self.file.validate_source()?;
        let mut planner = EndingPlanner { target, pending_cr: None, emit };
        let mut offset = 0;
        for chunk in snapshot.source_chunks(0..snapshot.len())? {
            let (bytes, encoding) = match chunk? {
                SourceChunk::Original { file, range, bytes, piece_range } => {
                    if !file.same_source(&self.file) {
                        return Err(EncodingError::WrongSource);
                    }
                    if range.start == piece_range.start {
                        self.require_boundary(range.start)?;
                    }
                    if range.end == piece_range.end {
                        self.require_boundary(range.end)?;
                    }
                    (bytes, self.detection.encoding)
                }
                SourceChunk::Added(bytes) => (Cow::Borrowed(bytes), Encoding::UTF8),
                SourceChunk::Decoded { .. } | SourceChunk::Opaque { .. } | SourceChunk::Preserved { .. } => {
                    return Err(EncodingError::WrongSource);
                }
            };
            let width = encoding.fixed_width();
            if width != 1 {
                for at in (0..bytes.len().saturating_sub(width - 1)).step_by(width) {
                    let unit = encoding.unit(&bytes, at).unwrap();
                    if unit == 10 || unit == 13 {
                        planner.newline(offset + at as u64..offset + at as u64 + width as u64, unit)?;
                    }
                }
            } else {
                for at in memchr::memchr2_iter(b'\r', b'\n', &bytes) {
                    planner.newline(offset + at as u64..offset + at as u64 + 1, bytes[at] as u32)?;
                }
            }
            offset += bytes.len() as u64;
            if planner.pending_cr.as_ref().is_some_and(|range| range.end < offset) {
                planner.flush_cr()?;
            }
        }
        planner.flush_cr()
    }

    pub fn save_plan(&self) -> SavePlan {
        SavePlan { encoding: self.detection.encoding, bom: self.detection.bom_len != 0, line_ending: None }
    }

    /// Preflight without touching a destination. UI surfaces unmappable chars
    /// and malformed conversion input before its atomic-save layer replaces a
    /// file. The same immutable snapshot and plan must be used for writing.
    pub fn validate_save(&self, snapshot: &Snapshot, plan: SavePlan) -> Result<(), EncodingError> {
        self.stream_save(snapshot, plan, &mut io::sink())
    }

    /// Validates first, then streams. A character error leaves `writer`
    /// untouched. Atomic replacement, permissions and fsync belong to KW-19.
    pub fn write_to(&self, snapshot: &Snapshot, plan: SavePlan, writer: &mut impl Write) -> Result<(), EncodingError> {
        self.validate_save(snapshot, plan)?;
        self.stream_save(snapshot, plan, writer)
    }

    fn stream_save(&self, snapshot: &Snapshot, plan: SavePlan, writer: &mut impl Write) -> Result<(), EncodingError> {
        if self.detection.encoding.iso2022() {
            return self.stream_iso_save(snapshot, plan, writer);
        }
        if plan.bom && plan.encoding.bom_bytes().is_empty() {
            return Err(EncodingError::UnsupportedEncoding(format!("BOM for {}", plan.encoding.name())));
        }
        self.file.validate_source()?;
        let preserve = plan.encoding == self.detection.encoding && plan.line_ending.is_none();
        if plan.bom {
            writer.write_all(plan.encoding.bom_bytes())?;
        }
        let mut output = TextOutput::new(plan, writer);
        let mut added = Utf8Input::default();
        let mut source_decoder = None;
        for chunk in snapshot.source_chunks(0..snapshot.len())? {
            match chunk? {
                SourceChunk::Original { file, range, bytes, piece_range } => {
                    // Original references are immutable handles; pointer
                    // equality identifies this source without comparing data.
                    if !file.same_source(&self.file) {
                        return Err(EncodingError::WrongSource);
                    }
                    let start = range.start.max(self.detection.bom_len as u64);
                    if start >= range.end {
                        continue;
                    }
                    added.finish()?;
                    if plan.encoding == self.detection.encoding && self.detection.encoding != Encoding::UTF8 {
                        if range.start == piece_range.start {
                            self.require_boundary(start)?;
                        }
                        if range.end == piece_range.end {
                            self.require_boundary(range.end)?;
                        }
                    }
                    let bytes = &bytes[(start - range.start) as usize..];
                    if preserve {
                        output.write_bytes(bytes)?;
                    } else if plan.encoding == self.detection.encoding {
                        output.copy_raw(bytes, self.detection.encoding)?;
                    } else {
                        let decoder = source_decoder.get_or_insert_with(|| self.detection.encoding.decoder());
                        transcode(decoder, bytes, false, &mut output)?;
                    }
                }
                SourceChunk::Added(bytes) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    finish_source(&mut source_decoder, &mut output)?;
                    added.feed(bytes, |text| output.feed(text))?;
                }
                SourceChunk::Decoded { .. } | SourceChunk::Opaque { .. } | SourceChunk::Preserved { .. } => {
                    return Err(EncodingError::WrongSource);
                }
            }
        }
        added.finish()?;
        finish_source(&mut source_decoder, &mut output)?;
        output.finish()
    }

    fn require_boundary(&self, at: u64) -> Result<(), EncodingError> {
        if at == self.detection.bom_len as u64 || at == self.file.len() {
            return Ok(());
        }
        let base = self.alignment_base(at as usize)?;
        let mut bytes = vec![0; ((at + 9).min(self.file.len()) - base as u64) as usize];
        self.file.read_into(base as u64, &mut bytes)?;
        let local = at as usize - base;
        let aligned = self.aligned(&bytes, local..local + 1, if base == 0 { self.detection.bom_len } else { 0 })?;
        if aligned.start != local {
            return Err(EncodingError::SplitCharacter(at));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Utf8Input {
    pending: Vec<u8>,
}
impl Utf8Input {
    fn feed(
        &mut self,
        mut bytes: &[u8],
        mut emit: impl FnMut(&str) -> Result<(), EncodingError>,
    ) -> Result<(), EncodingError> {
        if !self.pending.is_empty() {
            while !bytes.is_empty() && self.pending.len() < 4 {
                self.pending.push(bytes[0]);
                bytes = &bytes[1..];
                match std::str::from_utf8(&self.pending) {
                    Ok(text) => {
                        emit(text)?;
                        self.pending.clear();
                        break;
                    }
                    Err(e) if e.error_len().is_some() => return Err(EncodingError::InvalidUtf8),
                    _ => {}
                }
            }
            if !self.pending.is_empty() {
                return Ok(());
            }
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => emit(text),
            Err(e) => {
                emit(std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap())?;
                if e.error_len().is_some() {
                    return Err(EncodingError::InvalidUtf8);
                }
                self.pending.extend_from_slice(&bytes[e.valid_up_to()..]);
                Ok(())
            }
        }
    }
    fn finish(&self) -> Result<(), EncodingError> {
        if self.pending.is_empty() { Ok(()) } else { Err(EncodingError::InvalidUtf8) }
    }
}

fn finish_source(decoder: &mut Option<Decoder>, output: &mut TextOutput<'_, impl Write>) -> Result<(), EncodingError> {
    if let Some(mut decoder) = decoder.take() {
        transcode(&mut decoder, b"", true, output)?;
    }
    Ok(())
}

fn transcode(
    decoder: &mut Decoder,
    bytes: &[u8],
    last: bool,
    output: &mut TextOutput<'_, impl Write>,
) -> Result<(), EncodingError> {
    let mut scratch = [0u8; SCRATCH];
    let mut at = 0;
    loop {
        let (result, read, written) = decoder.decode_to_utf8_without_replacement(&bytes[at..], &mut scratch, last);
        output.feed(std::str::from_utf8(&scratch[..written]).unwrap())?;
        at += read;
        match result {
            DecoderResult::InputEmpty => return Ok(()),
            DecoderResult::Malformed(_, _) => return Err(EncodingError::MalformedSource),
            DecoderResult::OutputFull => {}
        }
    }
}

struct TextOutput<'a, W> {
    plan: SavePlan,
    encoder: Encoder,
    writer: &'a mut W,
    pending_cr: bool,
    iso_raw_state: Option<iso2022::State>,
    iso_pending: Vec<u8>,
}

impl<'a, W: Write> TextOutput<'a, W> {
    fn new(plan: SavePlan, writer: &'a mut W) -> Self {
        Self {
            plan,
            encoder: plan.encoding.encoder(),
            writer,
            pending_cr: false,
            iso_raw_state: None,
            iso_pending: Vec::new(),
        }
    }
    fn feed(&mut self, text: &str) -> Result<(), EncodingError> {
        let Some(ending) = self.plan.line_ending else {
            return self.encode(text);
        };
        let mut start = 0;
        for (at, ch) in text.char_indices() {
            if self.pending_cr {
                self.encode(ending.text())?;
                self.pending_cr = false;
                if ch == '\n' {
                    start = at + 1;
                    continue;
                }
            }
            if ch == '\r' || ch == '\n' {
                self.encode(&text[start..at])?;
                if ch == '\r' {
                    self.pending_cr = true;
                } else {
                    self.encode(ending.text())?;
                }
                start = at + 1;
            }
        }
        self.encode(&text[start..])
    }

    // Same-encoding ending changes do not decode/re-encode non-newline bytes.
    // This retains malformed sequences and legacy aliases byte for byte.
    fn copy_raw(&mut self, bytes: &[u8], encoding: Encoding) -> Result<(), EncodingError> {
        let ending = self.plan.line_ending.unwrap();
        let width = encoding.fixed_width();
        let mut start = 0;
        let mut visit = |at: usize, unit: u32| -> Result<(), EncodingError> {
            if unit != 10 && unit != 13 {
                return Ok(());
            }
            if at > start {
                if self.pending_cr {
                    self.encode(ending.text())?;
                    self.pending_cr = false;
                }
                self.write_bytes(&bytes[start..at])?;
            }
            if self.pending_cr {
                self.encode(ending.text())?;
                self.pending_cr = false;
                if unit == 10 {
                    start = at + width;
                    return Ok(());
                }
            }
            if unit == 13 {
                self.pending_cr = true;
            } else {
                self.encode(ending.text())?;
            }
            start = at + width;
            Ok(())
        };
        if width != 1 {
            for at in (0..bytes.len().saturating_sub(width - 1)).step_by(width) {
                visit(at, encoding.unit(bytes, at).unwrap())?;
            }
        } else {
            for at in memchr::memchr2_iter(b'\r', b'\n', bytes) {
                visit(at, bytes[at] as u32)?;
            }
        }
        if start < bytes.len() {
            if self.pending_cr {
                self.encode(ending.text())?;
                self.pending_cr = false;
            }
            self.write_bytes(&bytes[start..])?;
        }
        Ok(())
    }
    fn flush_iso_pending(&mut self) -> Result<(), EncodingError> {
        if !self.iso_pending.is_empty() {
            self.writer.write_all(&self.iso_pending)?;
        }
        self.iso_pending.clear();
        Ok(())
    }
    fn write_bytes(&mut self, mut bytes: &[u8]) -> Result<(), EncodingError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.plan.encoding.iso2022() || self.iso_raw_state == Some(iso2022::State::Raw) {
            self.writer.write_all(bytes)?;
            return Ok(());
        }
        while !bytes.is_empty() {
            if !self.iso_pending.is_empty() {
                if self.iso_pending.len() < 3 {
                    let n = (3 - self.iso_pending.len()).min(bytes.len());
                    self.iso_pending.extend_from_slice(&bytes[..n]);
                    bytes = &bytes[n..];
                    continue;
                }
                // A designation following another supersedes it. Keep the
                // last one without introducing a WHATWG output-flag error.
                if bytes[0] == 0x1b {
                    self.iso_pending.clear();
                } else {
                    self.flush_iso_pending()?;
                }
            }
            let n = memchr::memchr(0x1b, bytes).unwrap_or(bytes.len());
            self.writer.write_all(&bytes[..n])?;
            bytes = &bytes[n..];
            if !bytes.is_empty() {
                self.iso_pending.push(0x1b);
                bytes = &bytes[1..];
            }
        }
        Ok(())
    }
    fn iso_begin(&mut self, state: iso2022::State) -> Result<(), EncodingError> {
        if self.pending_cr {
            self.encode(self.plan.line_ending.unwrap().text())?;
            self.pending_cr = false;
        }
        let current = match self.iso_raw_state {
            Some(current) => current,
            None => {
                self.flush_encoder()?;
                iso2022::State::Ascii
            }
        };
        if state != iso2022::State::Raw && current != state {
            self.write_bytes(state.escape())?;
        }
        if state == iso2022::State::Raw {
            self.flush_iso_pending()?;
        }
        self.iso_raw_state = Some(state);
        Ok(())
    }
    fn flush_encoder(&mut self) -> Result<(), EncodingError> {
        let mut scratch = [0; 32];
        let (result, _, written) = self.encoder.encode_from_utf8_without_replacement("", &mut scratch, true);
        if result != EncoderResult::InputEmpty {
            return Err(EncodingError::MalformedSource);
        }
        self.write_bytes(&scratch[..written])?;
        Ok(())
    }
    fn encode(&mut self, mut text: &str) -> Result<(), EncodingError> {
        if text.is_empty() {
            return Ok(());
        }
        if let Some(state) = self.iso_raw_state.take() {
            if state != iso2022::State::Ascii {
                self.write_bytes(iso2022::State::Ascii.escape())?;
            }
            self.encoder = self.plan.encoding.encoder();
        }
        let mut scratch = [0u8; SCRATCH];
        loop {
            let (result, read, written) = self.encoder.encode_from_utf8_without_replacement(text, &mut scratch, false);
            self.write_bytes(&scratch[..written])?;
            text = &text[read..];
            match result {
                EncoderResult::InputEmpty => return Ok(()),
                EncoderResult::Unmappable(character) => {
                    return Err(EncodingError::Unmappable { character, encoding: self.plan.encoding.name() });
                }
                EncoderResult::OutputFull => {}
            }
        }
    }
    fn finish(&mut self) -> Result<(), EncodingError> {
        if self.pending_cr {
            self.encode(self.plan.line_ending.unwrap().text())?;
            self.pending_cr = false;
        }
        if self.iso_raw_state.is_none() {
            self.flush_encoder()?;
        }
        self.flush_iso_pending()
    }
}
