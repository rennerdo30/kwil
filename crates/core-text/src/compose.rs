//! New content made of kept ranges of a snapshot and added text, packed into
//! few blocks. Every kept character keeps the bytes of its file, so moving text
//! never re-encodes it. The cost follows the bytes, not the number of parts.
use super::*;
use crate::Snapshot;

/// ISO-2022-JP text depends on the escape before it, so its parts stay pieces
/// of the source. Saving them takes quadratic time: a second for this many,
/// 15 seconds for four times as many.
const MAX_PIECES: usize = 2_000;

/// Equal atoms in a row whose original bytes are not what encoding their text
/// would give, or that are no text at all.
struct Exact {
    /// Offset from the start of the collected range.
    at: usize,
    count: usize,
    /// Logical and original length of each atom.
    width: usize,
    raw_width: usize,
    raw: usize,
    opaque: bool,
    encoding: Encoding,
}
impl Exact {
    fn end(&self) -> usize {
        self.at + self.count * self.width
    }
}

/// A range of a snapshot as plain bytes plus the atoms that need their own.
#[derive(Default)]
struct Collected {
    bytes: Vec<u8>,
    raw: Vec<u8>,
    exact: Vec<Exact>,
}
impl Collected {
    /// `None` if the range holds text that depends on what comes before it.
    fn read(tree: &Tree, range: Range<u64>) -> io::Result<Option<Self>> {
        let mut found = Self { bytes: Vec::with_capacity((range.end - range.start) as usize), ..Self::default() };
        for chunk in SourceChunks::new(tree, range) {
            let at = found.bytes.len();
            match chunk.map_err(io::Error::other)? {
                SourceChunk::Added(bytes) => found.bytes.extend_from_slice(bytes),
                SourceChunk::Original { bytes, .. } => found.bytes.extend_from_slice(&bytes),
                SourceChunk::Decoded { origin, range, bytes } => {
                    if origin.interpretation().encoding.iso2022() {
                        return Ok(None);
                    }
                    found.bytes.extend_from_slice(bytes);
                    found.decoded(at, origin, range, bytes)?;
                }
                SourceChunk::Opaque { encoding, bytes, raw_bytes, raw_offsets }
                | SourceChunk::Preserved { encoding, bytes, raw_bytes, raw_offsets } => {
                    if encoding.iso2022() {
                        return Ok(None);
                    }
                    found.bytes.extend_from_slice(bytes);
                    let base = offset_at(raw_offsets, 0);
                    let mut first = 0;
                    while first < bytes.len() {
                        let mut last = first + 1;
                        while !atom_boundary(raw_offsets, last) {
                            last += 1;
                        }
                        let raw =
                            offset_at(raw_offsets, first as u64) - base..offset_at(raw_offsets, last as u64) - base;
                        found.push(at + first, last - first, &raw_bytes[raw], bytes[first] == 0xff, encoding);
                        first = last;
                    }
                }
            }
        }
        Ok(Some(found))
    }

    fn decoded(&mut self, base: usize, origin: &DecodedSnapshot, range: Range<u64>, bytes: &[u8]) -> io::Result<()> {
        let encoding = origin.interpretation().encoding;
        // Valid UTF-8 is its own encoding. FF stands for an unreadable byte.
        if encoding == Encoding::UTF8 && memchr::memchr(0xff, bytes).is_none() {
            return Ok(());
        }
        let covering = crate::decoded_piece::validate_range(origin, range.clone())?;
        let mut encoder = encoding.encoder();
        for atom in origin.atoms(covering).map_err(io::Error::other)? {
            let atom = atom.map_err(io::Error::other)?;
            let whole = atom.logical.start >= range.start && atom.logical.end <= range.end;
            let opaque = matches!(atom.content, crate::decoded_backing::AtomContent::Opaque);
            let exact = match atom.content {
                crate::decoded_backing::AtomContent::Text(text) => {
                    whole && !is_canonical(encoding, &mut encoder, text, atom.raw_bytes)
                }
                crate::decoded_backing::AtomContent::Opaque => true,
            };
            if exact {
                let at = base + (atom.logical.start - range.start) as usize;
                self.push(at, (atom.logical.end - atom.logical.start) as usize, atom.raw_bytes, opaque, encoding);
            }
        }
        Ok(())
    }

    fn push(&mut self, at: usize, width: usize, raw: &[u8], opaque: bool, encoding: Encoding) {
        match self.exact.last_mut() {
            Some(last)
                if last.end() == at
                    && (last.width, last.raw_width, last.opaque) == (width, raw.len(), opaque)
                    && last.encoding == encoding =>
            {
                last.count += 1;
            }
            _ => self.exact.push(Exact {
                at,
                count: 1,
                width,
                raw_width: raw.len(),
                raw: self.raw.len(),
                opaque,
                encoding,
            }),
        }
        self.raw.extend_from_slice(raw);
    }

    fn feed(&self, builder: &mut ImportBuilder<'_>, range: Range<usize>) -> io::Result<()> {
        let mut at = range.start;
        let from = self.exact.partition_point(|exact| exact.end() <= range.start);
        for exact in self.exact[from..].iter().take_while(|exact| exact.at < range.end) {
            for index in at.saturating_sub(exact.at) / exact.width..exact.count {
                let atom = exact.at + index * exact.width;
                let end = atom + exact.width;
                if atom >= range.end {
                    break;
                }
                if atom < at || end > range.end {
                    // Half of a character pair has no bytes of its own.
                    let end = end.min(range.end);
                    builder.text(&self.bytes[at..end])?;
                    at = end;
                    continue;
                }
                builder.text(&self.bytes[at..atom])?;
                builder.switch(exact.encoding)?;
                let raw = &self.raw[exact.raw + index * exact.raw_width..][..exact.raw_width];
                if exact.opaque {
                    builder.opaque(raw)?;
                } else {
                    builder.preserved(&self.bytes[atom..end], raw)?;
                }
                at = end;
            }
        }
        builder.text(&self.bytes[at..range.end])
    }
}

enum Target<'a> {
    Blocks(Collected, Box<ImportBuilder<'a>>),
    Pieces(Tree, usize),
}

/// Built in order with `keep` and `text`. See the module documentation.
pub struct Composer<'a> {
    source: Tree,
    range: Range<u64>,
    budget: &'a Arc<AddBudget>,
    target: Target<'a>,
    /// Kept ranges that follow each other are one part.
    pending: Range<u64>,
}
impl<'a> Composer<'a> {
    pub(crate) fn new(source: Tree, range: Range<u64>, budget: &'a Arc<AddBudget>) -> io::Result<Self> {
        let target = match Collected::read(&source, range.clone())? {
            Some(collected) => {
                let size = collected.bytes.len().min(ADD_BLOCK);
                Target::Blocks(collected, Box::new(ImportBuilder::sized(Encoding::UTF8, budget, size)))
            }
            None => Target::Pieces(None, 0),
        };
        let pending = range.start..range.start;
        Ok(Self { source, range, budget, target, pending })
    }

    /// Append a part of the collected range, with the original bytes of every
    /// character that is completely inside.
    pub fn keep(&mut self, range: Range<u64>) -> io::Result<()> {
        if range.start > range.end || range.start < self.range.start || range.end > self.range.end {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "kept range outside the collected text"));
        }
        if self.pending.end != range.start {
            self.settle()?;
            self.pending.start = range.start;
        }
        self.pending.end = range.end;
        Ok(())
    }

    pub fn text(&mut self, text: &str) -> io::Result<()> {
        self.settle()?;
        match &mut self.target {
            Target::Blocks(_, builder) => builder.text(text.as_bytes()),
            Target::Pieces(tree, pieces) => {
                *pieces += 1;
                *tree = join(tree.take(), added(text.as_bytes(), self.budget)?);
                Ok(())
            }
        }
    }

    fn settle(&mut self) -> io::Result<()> {
        let range = std::mem::replace(&mut self.pending, 0..0);
        self.pending = range.end..range.end;
        if range.is_empty() {
            return Ok(());
        }
        match &mut self.target {
            Target::Blocks(collected, builder) => {
                let start = self.range.start;
                collected.feed(builder, (range.start - start) as usize..(range.end - start) as usize)
            }
            Target::Pieces(tree, pieces) => {
                *pieces += 1;
                if *pieces > MAX_PIECES {
                    return Err(io::Error::from(io::ErrorKind::FileTooLarge));
                }
                let (_, tail) = split(self.source.clone(), range.start).map_err(io::Error::other)?;
                let (part, _) = split(tail, range.end - range.start).map_err(io::Error::other)?;
                *tree = join(tree.take(), part);
                Ok(())
            }
        }
    }

    /// `FileTooLarge` means too many parts for text that cannot be packed.
    pub fn finish(mut self) -> io::Result<Snapshot> {
        self.settle()?;
        Ok(crate::Buffer::recovery_snapshot(match self.target {
            Target::Blocks(_, builder) => builder.finish()?,
            Target::Pieces(tree, _) => tree,
        }))
    }
}

#[cfg(test)]
mod tests {
    use crate::decoded_backing::{DecodedBacking, Interpretation};
    use crate::encoding::{Encoding, SavePlan, write_snapshot};
    use crate::{Buffer, Snapshot, TextFile};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    fn with_file(raw: &[u8], encoding: Encoding, bom: usize, check: impl FnOnce(Buffer, SavePlan)) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!("kwil-compose-{}-{next}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("source");
        std::fs::write(&path, raw).unwrap();
        let file = TextFile::open(&path).unwrap();
        let interpretation = Interpretation::new(encoding, bom).unwrap();
        let backing = DecodedBacking::prepare(&file, interpretation, &directory, &AtomicBool::new(false)).unwrap();
        let buffer = Buffer::from_decoded(backing.snapshot()).unwrap();
        check(buffer, SavePlan { encoding, bom: bom > 0, line_ending: None });
        assert!(backing.try_retire().is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }
    fn saved(snapshot: &Snapshot, plan: SavePlan) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_snapshot(snapshot, plan, &mut bytes).unwrap();
        bytes
    }

    #[test]
    fn moved_lines_keep_the_bytes_of_their_file_in_every_encoding() {
        let label = |name| Encoding::for_label(name).unwrap();
        // Unreadable bytes, aliases and characters their encoder does not write.
        for (encoding, lines) in [
            (Encoding::UTF8, [&b"b\x92x"[..], &b"a\xe9"[..], &b"\xe6\x97\xa5\xff\xc0"[..]]),
            (label("euc-jp"), [&b"\x8f\xb0\xa2z"[..], &b"\xc6\xfc"[..], &b"a\x8f"[..]]),
            (label("shift_jis"), [&b"\x87\x9a"[..], &b"\x81\xe6"[..], &b"\xfd\xb1"[..]]),
            (label("big5"), [&b"\x88\x62"[..], &b"a"[..], &b"\xff\xa4\xe9"[..]]),
            (label("windows-1252"), [&b"5 \xb5m"[..], &b"\x81"[..], &b"caf\xe9"[..]]),
            (Encoding::ISO2022_JP, [&b"\x1b$BF|\x1b(B"[..], &b"a"[..], &b"\x1b(I1\x1b(B"[..]]),
        ] {
            let raw = lines.join(&b'\n');
            with_file(&raw, encoding, 0, |mut buffer, plan| {
                let source = buffer.snapshot();
                let starts: Vec<_> = (0..3).map(|line| source.line_start(line).unwrap().unwrap()).collect();
                let line = |at: usize| starts[at]..starts.get(at + 1).map_or(source.len(), |next| next - 1);
                let importer = buffer.snapshot_importer();
                let mut composer = importer.composer(&source, 0..source.len()).unwrap();
                for at in [2, 0, 1] {
                    composer.keep(line(at)).unwrap();
                    composer.text(if at == 1 { "" } else { "\n" }).unwrap();
                }
                let moved = composer.finish().unwrap();
                buffer.delete(0..source.len()).unwrap();
                buffer.insert_snapshot_range(0, &moved, 0..moved.len()).unwrap();
                let expected = [lines[2], lines[0], lines[1]].join(&b'\n');
                assert_eq!(saved(&buffer.snapshot(), plan), expected, "{}", encoding.name());
                // Moving moved text again reads the packed blocks.
                let packed = buffer.snapshot();
                let mut composer = importer.composer(&packed, 0..packed.len()).unwrap();
                let first = packed.line_start(1).unwrap().unwrap();
                composer.keep(first..packed.len()).unwrap();
                composer.text("\n").unwrap();
                composer.keep(0..first - 1).unwrap();
                let again = composer.finish().unwrap();
                assert_eq!(saved(&again, plan), [lines[0], lines[1], lines[2]].join(&b'\n'), "{}", encoding.name());
            });
        }
    }

    #[test]
    fn many_short_parts_need_few_blocks_and_nodes() {
        let line = b"\x93\xfa\n";
        let raw = line.repeat(100_000);
        with_file(&raw, Encoding::for_label("shift_jis").unwrap(), 0, |buffer, plan| {
            let source = buffer.snapshot();
            let importer = buffer.snapshot_importer();
            let mut composer = importer.composer(&source, 0..source.len()).unwrap();
            for line in (0..100_000).rev() {
                composer.keep(line * 4..line * 4 + 4).unwrap();
            }
            let moved = composer.finish().unwrap();
            assert_eq!(saved(&moved, plan), raw);
            assert!(moved.storage_resources().tree_nodes < 32, "{:?}", moved.storage_resources());
        });
    }

    #[test]
    fn half_of_a_character_pair_becomes_text_and_ranges_are_checked() {
        // One Big5 code that stands for two characters.
        with_file(b"\x88\x62x", Encoding::for_label("big5").unwrap(), 0, |buffer, _| {
            let source = buffer.snapshot();
            assert_eq!(source.len(), 5);
            let importer = buffer.snapshot_importer();
            let mut composer = importer.composer(&source, 0..5).unwrap();
            composer.keep(2..5).unwrap();
            assert!(composer.keep(4..6).is_err());
            let mut bytes = Vec::new();
            composer.finish().unwrap().write_to(&mut bytes).unwrap();
            assert_eq!(bytes, "\u{304}x".as_bytes());
        });
    }
}
