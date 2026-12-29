//! SOURCE ONLY acceptance candidates; NOT RUN by the author.
use super::*;
use crate::{Buffer, TextFile};
fn snapshot(bytes: &[u8]) -> Snapshot {
    let mut buffer = Buffer::empty();
    buffer.insert(0, bytes).unwrap();
    buffer.snapshot()
}
fn one<T>(mut poll: impl FnMut(&mut ReadWork, &AtomicBool) -> Step<T>) -> T {
    for _ in 0..500_000 {
        match poll(&mut ReadWork::new(1, 1), &AtomicBool::new(false)) {
            Step::Ready(value) => return value,
            Step::Pending => {}
            Step::Cancelled => panic!("unexpected cancellation"),
            Step::Failed(error) => panic!("{error}"),
        }
    }
    panic!("query lost its continuation under one-byte quanta")
}
#[test]
fn fragmented_tree_line_rank_and_complete_terminators_are_exact() {
    let mut buffer = Buffer::empty();
    for byte in b"A\r\nB\n\nC\r".iter().rev() {
        buffer.insert(0, &[*byte]).unwrap();
    }
    let snapshot = buffer.snapshot();
    let expected = [
        LineSpan { start: 0, content_end: 1, end: 3, terminator: Terminator::CrLf },
        LineSpan { start: 3, content_end: 4, end: 5, terminator: Terminator::Lf },
        LineSpan { start: 5, content_end: 5, end: 6, terminator: Terminator::Lf },
        LineSpan { start: 6, content_end: 7, end: 8, terminator: Terminator::Cr },
        LineSpan { start: 8, content_end: 8, end: 8, terminator: Terminator::None },
    ];
    for (line, expected) in expected.into_iter().enumerate() {
        let mut query = LayoutLineQuery::new(line as u64);
        assert_eq!(one(|work, cancel| query.poll(&snapshot, work, cancel)), expected);
    }
    for at in 0..=snapshot.len() {
        let mut query = LayoutRankQuery::new(at);
        let actual = one(|work, cancel| query.poll(&snapshot, work, cancel));
        let (line, column) = snapshot.offset_to_line_col(at).unwrap().unwrap();
        assert_eq!(actual, Rank { line, column });
    }
}
#[test]
fn pending_cursor_read_is_atomic_and_short_prefix_advances() {
    let mut buffer = Buffer::empty();
    buffer.insert(0, b"cd").unwrap();
    buffer.insert(0, b"ab").unwrap();
    let snapshot = buffer.snapshot();
    let root = snapshot.root.as_ref().unwrap().clone();
    let mut query = LayoutReadQuery::new(0, 4);
    let mut logical = [77; 4];
    let mut raw = [55; 16];
    assert!(matches!(
        query.poll(&snapshot, &mut logical, &mut raw, &mut ReadWork::new(0, 0), &AtomicBool::new(false)),
        Step::Pending
    ));
    assert_eq!(logical, [77; 4]);
    assert_eq!(raw, [55; 16]);
    let chunk = one(|work, cancel| query.poll(&snapshot, &mut logical, &mut raw, work, cancel)).unwrap();
    assert!((1..=4).contains(&chunk.logical_len));
    assert_eq!(&logical[..chunk.logical_len], &b"abcd"[..chunk.logical_len]);
    drop(query);
    assert!(Arc::ptr_eq(snapshot.root.as_ref().unwrap(), &root));
}
#[test]
fn cancellation_query_change_and_invalid_read_keep_output_untouched() {
    let first = snapshot(b"one\ntwo");
    let second = snapshot(b"other");
    let mut query = LayoutRankQuery::new(5);
    assert!(matches!(query.poll(&first, &mut ReadWork::new(1, 1), &AtomicBool::new(false)), Step::Pending));
    assert!(matches!(
        query.poll(&second, &mut ReadWork::new(100, 100), &AtomicBool::new(false)),
        Step::Failed(InputError::QueryChanged)
    ));
    let mut read = LayoutReadQuery::new(0, 3);
    let mut output = [77; 3];
    let mut raw = [55; 8];
    assert!(matches!(
        read.poll(&first, &mut output, &mut raw, &mut ReadWork::new(100, 100), &AtomicBool::new(true)),
        Step::Cancelled
    ));
    assert_eq!(output, [77; 3]);
    assert_eq!(raw, [55; 8]);
    let mut invalid = LayoutReadQuery::new(100, 3);
    assert!(matches!(
        invalid.poll(&first, &mut output, &mut raw, &mut ReadWork::new(100, 100), &AtomicBool::new(false)),
        Step::Failed(InputError::Range)
    ));
    assert_eq!(output, [77; 3]);
    assert_eq!(raw, [55; 8]);
}

struct Directory(std::path::PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kwil-worker-layout-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}
#[test]
fn existing_byte_rank_checkpoints_bound_giant_line_seeks() {
    let directory = Directory::new();
    let path = directory.0.join("input");
    let mut bytes = vec![b'x'; 2 * super::super::ADD_BLOCK + 7];
    bytes.extend_from_slice(b"\r\nZ\r");
    std::fs::write(&path, &bytes).unwrap();
    let file = TextFile::open(&path).unwrap();
    file.build_index(1).unwrap();
    let snapshot = Buffer::from_file(file).unwrap().snapshot();
    let mut query = LayoutLineQuery::new(1);
    let actual = one(|work, cancel| query.poll(&snapshot, work, cancel));
    assert_eq!(
        actual,
        LineSpan {
            start: bytes.len() as u64 - 2,
            content_end: bytes.len() as u64 - 1,
            end: bytes.len() as u64,
            terminator: Terminator::Cr
        }
    );
    let mut rank = LayoutRankQuery::new(bytes.len() as u64 - 4);
    assert_eq!(
        one(|work, cancel| rank.poll(&snapshot, work, cancel)),
        Rank { line: 0, column: bytes.len() as u64 - 4 }
    );
    drop(snapshot);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn changed_original_is_reported_without_publishing_bytes() {
    let directory = Directory::new();
    let path = directory.0.join("input");
    std::fs::write(&path, b"before\n").unwrap();
    let file = TextFile::open(&path).unwrap();
    file.build_index(1).unwrap();
    let snapshot = Buffer::from_file(file).unwrap().snapshot();
    std::fs::write(&path, b"after\na lot more\n").unwrap();
    let mut read = LayoutReadQuery::new(0, 1);
    let mut output = [77; 1];
    let mut raw = [55; 8];
    let mut changed = false;
    for _ in 0..1000 {
        match read.poll(&snapshot, &mut output, &mut raw, &mut ReadWork::new(1, 1), &AtomicBool::new(false)) {
            Step::Pending => {}
            Step::Failed(InputError::SourceChanged) => {
                changed = true;
                break;
            }
            _ => panic!("source mutation must remain typed"),
        }
        assert_eq!(output, [77; 1]);
        assert_eq!(raw, [55; 8]);
    }
    assert!(changed);
    assert_eq!(output, [77; 1]);
    assert_eq!(raw, [55; 8]);
    drop(read);
    drop(snapshot);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn detached_and_decoded_opaque_provenance_resume_without_style_fabrication() {
    let encoding = crate::encoding::Encoding::for_label("big5").unwrap();
    let budget = super::super::AddBudget::new(1024, Arc::new(()));
    let mut builder = super::super::ImportBuilder::new(encoding, &budget);
    builder.text(b"a").unwrap();
    builder.preserved("Ê\u{304}".as_bytes(), b"\x88\x62").unwrap();
    builder.opaque(b"\xff").unwrap();
    builder.text(b"Z").unwrap();
    let snapshot = Buffer::recovery_snapshot(builder.finish().unwrap());
    for (at, range, opaque) in [(1, 1..5, false), (3, 1..5, false), (5, 5..6, true), (6, 6..7, false)] {
        let mut query = LayoutProvenanceQuery::new(at);
        assert_eq!(one(|work, cancel| query.poll(&snapshot, work, cancel)), LayoutProvenance { source: range, opaque });
    }
    let directory = Directory::new();
    let mut raw = &b"a\x88\x62\xffZ"[..];
    let backing = crate::decoded_backing::DecodedBacking::prepare_from_reader(
        &mut raw,
        5,
        crate::decoded_backing::Interpretation::new(encoding, 0).unwrap(),
        &directory.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    let buffer = Buffer::from_decoded(backing.snapshot()).unwrap();
    let snapshot = buffer.snapshot();
    // Text is described from the byte that was asked for.
    for (at, range, opaque) in [(1, 1..5, false), (3, 3..5, false), (5, 5..6, true)] {
        let mut query = LayoutProvenanceQuery::new(at);
        assert_eq!(one(|work, cancel| query.poll(&snapshot, work, cancel)), LayoutProvenance { source: range, opaque });
    }
    drop(snapshot);
    drop(buffer);
    assert!(backing.try_retire().is_ok());
}

#[test]
fn decoded_provenance_agrees_with_the_decoder_for_every_byte() {
    use crate::decoded_backing::{AtomKind, Boundary, DecodedBacking, Interpretation, ResumeBoundary};
    let samples: [(&str, &[u8]); 7] = [
        ("utf-8", b"a\xff\xfe \xe6\x97\xa5\xe6\x97 \xc3\xbf\xc3\xc3\xbc\r\n\x80z"),
        ("big5", b"a\x88\x62\xffZ\x88 \xa4\xa4"),
        ("shift_jis", b"\x93\xfa\x96{ \xfd\xfe\x93"),
        ("euc-kr", b"\xc7\xd1\xb1\xdb\xff \xc7"),
        ("windows-1252", b"Gr\xfc\xdfe \xff\x81\x8d"),
        ("utf-16le", b"a\0\xff\0\x3d\xd8\x69\xdc\x3d\xd8b\0"),
        ("iso-2022-jp", b"a\x1b$BF|\x1b(B\xff b\x1b$BF"),
    ];
    for (label, raw) in samples {
        let encoding = crate::encoding::Encoding::for_label(label).unwrap();
        let directory = Directory::new();
        let interpretation = Interpretation::new(encoding, 0).unwrap();
        let cancel = AtomicBool::new(false);
        let backing =
            DecodedBacking::prepare_from_reader(&mut &raw[..], raw.len() as u64, interpretation, &directory.0, &cancel)
                .unwrap();
        let origin = backing.snapshot();
        let buffer = Buffer::from_decoded(backing.snapshot()).unwrap();
        let snapshot = buffer.snapshot();
        let opaque_at = |at: u64| {
            let boundary = ResumeBoundary::new(&origin, at).poll(&origin, &cancel, &mut |_| Ok(true)).unwrap().unwrap();
            let at = match boundary {
                Boundary::Interior { kind, .. } => return kind == AtomKind::Opaque,
                Boundary::Exact { raw, .. } => raw,
                Boundary::Bom { .. } => panic!("no BOM here"),
            };
            let mut atom = crate::decoded_backing::ResumeAtom::at(&origin, at, None);
            let size = atom.poll(&origin.raw_bytes()[at as usize..], &cancel, &mut |_| Ok(true)).unwrap().unwrap();
            size.kind == AtomKind::Opaque
        };
        let mut seen = 0;
        for at in 0..snapshot.len() {
            let mut query = LayoutProvenanceQuery::new(at);
            let span = one(|work, cancel| query.poll(&snapshot, work, cancel));
            assert!(span.source.contains(&at));
            for byte in span.source {
                assert_eq!(opaque_at(byte), span.opaque, "{label} byte {byte}");
                seen += u32::from(span.opaque);
            }
        }
        assert_eq!(seen > 0, label != "windows-1252", "{label}: every byte is a character only there");
        drop((origin, snapshot, buffer));
        assert!(backing.try_retire().is_ok());
    }
}

#[test]
fn decoded_text_provenance_covers_the_run_up_to_the_next_opaque_byte() {
    // One lookup per character replayed the decoder from its checkpoint each
    // time: 200 ms for a page of a 5 KB file.
    const READ: usize = 4096;
    let text = "ordinary text, Gr\u{fc}\u{df}e, \u{65e5}\u{672c}\u{8a9e}\r\n".repeat(900);
    let mut raw = text.clone().into_bytes();
    raw.extend_from_slice(b"\xff\xfeend");
    let directory = Directory::new();
    let backing = crate::decoded_backing::DecodedBacking::prepare_from_reader(
        &mut &raw[..],
        raw.len() as u64,
        crate::decoded_backing::Interpretation::new(crate::encoding::Encoding::UTF8, 0).unwrap(),
        &directory.0,
        &AtomicBool::new(false),
    )
    .unwrap();
    let buffer = Buffer::from_decoded(backing.snapshot()).unwrap();
    let snapshot = buffer.snapshot();
    let (mut read, mut original) = (vec![0; READ], vec![0; READ]);
    let mut query = LayoutReadQuery::new(7, READ);
    let chunk = one(|work, cancel| query.poll(&snapshot, &mut read, &mut original, work, cancel)).unwrap();
    assert_eq!(chunk.logical_len, READ, "one read is a whole window, not one character");
    assert_eq!(read, &text.as_bytes()[7..7 + READ]);
    drop(query);
    let (mut at, mut lookups) = (0, 0);
    while at < text.len() as u64 {
        let mut query = LayoutProvenanceQuery::new(at);
        // `one` pauses after every single operation.
        let span = one(|work, cancel| query.poll(&snapshot, work, cancel));
        assert!(!span.opaque && span.source.start == at && span.source.end > at);
        assert!(span.source.end - at < TEXT_RUN + 8, "bounded");
        assert!(text.is_char_boundary(span.source.end as usize));
        (at, lookups) = (span.source.end, lookups + 1);
    }
    assert_eq!(at, text.len() as u64, "a run ends where opaque bytes begin");
    assert_eq!(lookups, text.len() as u64 / TEXT_RUN + 1);
    for at in [at, at + 1] {
        let mut query = LayoutProvenanceQuery::new(at);
        let span = one(|work, cancel| query.poll(&snapshot, work, cancel));
        assert_eq!(span, LayoutProvenance { source: at..at + 1, opaque: true });
    }
    drop(snapshot);
    drop(buffer);
    assert!(backing.try_retire().is_ok());
}
