//! Clicks, motions, edits and scrolling against the page on screen: what the
//! host reports as changed is all a frontend has to paint, and the worker and
//! the page on screen give the same answers.
use super::{ContinueTest as _, Fixture, *};
use crate::Cursor;

const COLUMNS: u16 = 12;
const ROWS: u16 = 6;
const TEXT: &str = "fn main() {\n\tlet 日本語 = \"wide words that wrap over rows\";\n\n    // e\u{301}\u{301} 👩‍👩‍👧 and more and more\n}\nshort\n\
                    a_very_long_word_without_any_break_at_all_that_is_cut\nmiddle line with words\n\tx\n\nlast words";

/// A small, repeatable source of random numbers.
struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

/// One painted row, from nothing but the page, the cursors and the text.
fn picture(fixture: &Fixture, row: usize) -> String {
    let page = fixture.host.page().expect("a page to paint");
    let Some(visual) = page.rows().get(row) else { return "empty".into() };
    let atoms: Vec<_> = page.atoms(row).iter().map(|atom| (atom.cells.clone(), atom.text())).collect();
    let cursors = fixture.host.visual_cursors().unwrap();
    let marks: Vec<_> = cursors
        .iter()
        .filter_map(|cursor| {
            let selection = cursor.anchor.min(cursor.head)..cursor.anchor.max(cursor.head);
            let cells: Vec<_> = page.selection_cells(row, selection).collect();
            let caret = page.source_to_screen(cursor.head, cursor.head_affinity).filter(|point| point.row == row);
            (!cells.is_empty() || caret.is_some()).then_some((cells, caret.map(|point| point.cell)))
        })
        .collect();
    let line = fixture.editor.byte_position(fixture.editor.primary_cursor().head).unwrap().0;
    format!("{} {} {atoms:?} {marks:?} {}", visual.logical_line, visual.continuation, line == visual.logical_line)
}

struct Screen(Vec<String>);
impl Screen {
    fn apply(&mut self, fixture: &Fixture, damage: &WrapHostDamage) {
        let rows = self.0.len() as i64;
        if !damage.full {
            let moved = |row: i64| self.0.get(usize::try_from(row + damage.scroll).ok()?).cloned();
            self.0 = (0..rows).map(|row| moved(row).unwrap_or_else(|| "copied from nowhere".into())).collect();
        }
        for row in damage.changed_rows() {
            self.0[row] = picture(fixture, row);
        }
    }
    fn check(&self, fixture: &Fixture, step: &str) {
        for (row, shown) in self.0.iter().enumerate() {
            assert_eq!(*shown, picture(fixture, row), "row {row} was not painted again after {step}");
        }
    }
}

impl Fixture {
    /// The editor changed the text; the next source is its new snapshot.
    fn edited(&mut self) {
        self.context.key.source.revision = self.editor.document().revision();
        self.source = Arc::new(CheckedSource {
            inner: SnapshotSource::new(self.context.key.source, self.editor.document().snapshot()),
            ui: thread::current().id(),
            worker: Mutex::new(None),
            reads: AtomicUsize::new(0),
            largest: AtomicUsize::new(0),
            gate: Mutex::new(None),
            panic_next: AtomicBool::new(false),
        });
        self.sync();
    }
    /// Carry out everything that was asked for, painting only what is reported.
    fn settle(&mut self, screen: &mut Screen) {
        for _ in 0..64 {
            self.host.answer_steps(&mut self.editor);
            if let Some(damage) = self.host.take_changed() {
                screen.apply(self, &damage);
            }
            if self.host.page().is_some() && !self.host.page_moving() && !self.host.needs_source() {
                return;
            }
            let publication = self.publish();
            screen.apply(self, &publication.damage);
        }
        panic!("the host never came to rest");
    }
    fn top(&self) -> (u64, u64) {
        let page = self.host.page().unwrap();
        (page.rows()[0].logical_line, page.top_offset)
    }
}

#[test]
fn wrap_host_random_input_reports_every_changed_row_and_matches_the_worker() {
    for seed in 1..=12u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut fixture = Fixture::new(TEXT, COLUMNS, ROWS, 0);
        let mut screen = Screen(vec![String::new(); usize::from(ROWS)]);
        fixture.settle(&mut screen);
        let mut undoable = false;
        for number in 0..120 {
            let revision = fixture.editor.document().revision();
            let extend = random.below(3) == 0;
            let motions = [VisualMotion::Up, VisualMotion::Down, VisualMotion::PageUp, VisualMotion::PageDown];
            let mut expected = None;
            let step = match random.below(8) {
                0 | 1 => {
                    // Below the last row a click means that row, as in the window.
                    let rows = fixture.host.page().unwrap().rows().len();
                    let (row, cell) = (random.below(rows), random.below(usize::from(COLUMNS) + 2));
                    let anchor = fixture.host.page().unwrap().anchor;
                    fixture.host.hit(&mut fixture.editor, row, cell, extend).unwrap();
                    assert_eq!(fixture.host.page().unwrap().anchor, anchor, "a click never scrolls");
                    assert!(!fixture.host.needs_source(), "a click needs no worker");
                    format!("click {row} {cell} {extend}")
                }
                2 | 3 => {
                    let (motion, count) = (motions[random.below(4)], 1 + random.below(3) as u32);
                    let budget = AllocationBudget::default();
                    let cursors = fixture.host.visual_cursors().unwrap();
                    let cursors = CursorSet::new(&budget, cursors, fixture.host.primary_index().unwrap()).unwrap();
                    let key = fixture.context.key;
                    let fence = NavigationFence { key, cursor_set_generation: 1, intent_generation: 1 };
                    let command = NavigationCommand { motion, count, extend };
                    let source = SnapshotSource::new(key.source, fixture.editor.document().snapshot());
                    let mut engine = LayoutEngine::new(budget).unwrap();
                    let answer = engine.navigate(fence, &source, cursors, command, &NoCancellation).unwrap();
                    expected = Some(answer.targets.cursors().to_vec());
                    fixture.host.navigate(motion, count, extend).unwrap();
                    format!("{motion:?} {count} {extend}")
                }
                4 => {
                    let rows = random.below(9) as i64 - 4;
                    fixture.host.scroll(rows).unwrap();
                    format!("scroll {rows}")
                }
                5 => {
                    let id = ["motion.left", "motion.right", "motion.lineEnd", "motion.documentStart"][random.below(4)];
                    let args = crate::CommandArgs { extend, ..Default::default() };
                    fixture.editor.execute(id, &args, 1).unwrap();
                    fixture.context.cursor_generation += 1;
                    let anchor = fixture.host.page().unwrap().anchor;
                    fixture.sync();
                    let page = fixture.host.page().expect("another cursor keeps the page");
                    assert_eq!(page.anchor, anchor);
                    fixture.host.reveal_cursor().unwrap();
                    id.into()
                }
                _ => {
                    // The first text is not an edit that can be undone.
                    let ids = ["edit.insert", "edit.insert", "edit.deleteBackward", "edit.undo"];
                    let id = ids[random.below(if undoable { 4 } else { 3 })];
                    undoable = id == "edit.insert";
                    let text = ["x", " ", "\n", "日", "two\nlines"][random.below(5)];
                    let args = crate::CommandArgs { text: Some(text.into()), ..Default::default() };
                    fixture.editor.execute(id, &args, 1).unwrap();
                    fixture.edited();
                    fixture.host.reveal_cursor().unwrap();
                    format!("{id} {text:?}")
                }
            };
            let typed = step.starts_with("edit.");
            fixture.settle(&mut screen);
            let step = format!("seed {seed}, step {number}: {step}");
            screen.check(&fixture, &step);
            let cursors = fixture.host.visual_cursors().unwrap();
            if let Some(expected) = expected {
                assert_eq!(cursors, expected, "{step}: not the worker's answer");
            }
            assert!(typed || fixture.editor.document().revision() == revision, "{step} changed the text");
            let text = {
                let mut bytes = Vec::new();
                fixture.editor.document().snapshot().write_to(&mut bytes).unwrap();
                String::from_utf8(bytes).unwrap()
            };
            for cursor in fixture.editor.cursors() {
                assert!(text.is_char_boundary(cursor.head as usize) && text.is_char_boundary(cursor.anchor as usize));
            }
            if !step.contains("scroll") {
                let cursor = cursors[fixture.host.primary_index().unwrap()];
                let point = SourcePoint { byte: cursor.head, affinity: cursor.head_affinity };
                assert!(fixture.host.page().unwrap().row_of(point).is_some(), "{step}: the cursor left the screen");
            }
        }
        fixture.finish();
    }
}

#[test]
fn wrap_host_an_edit_keeps_the_place_and_changes_only_its_row() {
    let text: String = (0..30).map(|n| format!("line {n:02}\n")).collect();
    let mut fixture = Fixture::new(&text, 20, 5, 0);
    let mut screen = Screen(vec![String::new(); 5]);
    fixture.settle(&mut screen);
    fixture.host.scroll(10).unwrap();
    fixture.settle(&mut screen);
    fixture.host.hit(&mut fixture.editor, 2, 7, false).unwrap();
    fixture.settle(&mut screen);
    let args = crate::CommandArgs { text: Some("x".into()), ..Default::default() };
    fixture.editor.execute("edit.insert", &args, 1).unwrap();
    fixture.edited();
    assert!(fixture.host.page().is_none(), "the page of the old text answers nothing");
    assert!(fixture.host.keeps_rows(), "but it stays on screen");
    assert_eq!(fixture.host.mutation_gate(), MutationGate::Allowed, "and the next letter is welcome");
    let publication = fixture.publish();
    assert_eq!(publication.damage.changed_rows().collect::<Vec<_>>(), [2]);
    assert_eq!((publication.damage.scroll, fixture.top()), (0, (10, 0)));
    assert!(!fixture.host.keeps_rows());

    // Bytes before the page move it in the file, not on the screen.
    fixture.editor.set_cursors(vec![Cursor::caret(0)], 0).unwrap();
    fixture.context.cursor_generation += 1;
    fixture.sync();
    let args = crate::CommandArgs { text: Some("some words ".into()), ..Default::default() };
    fixture.editor.execute("edit.insert", &args, 1).unwrap();
    fixture.edited();
    let publication = fixture.publish();
    assert_eq!((publication.damage.changed_rows().count(), fixture.top()), (0, (10, 0)));
    fixture.finish();
}

#[test]
fn wrap_host_escape_keeps_the_page_that_is_wanted_and_retries_a_failed_one() {
    let mut fixture = Fixture::new("abcdefghijklmnop", 4, 2, 0);
    let (gate, entered) = fixture.source.block_next();
    fixture.drive();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    fixture.host.navigate(VisualMotion::Down, 1, false).unwrap();
    assert_eq!(fixture.host.cancel_steps(CancelReason::Escape).records, 1);
    gate.release();
    assert!(fixture.publish().relative_id.is_none());
    assert!(fixture.host.page().is_some(), "Escape stopped the motion, not the page");
    assert_eq!(fixture.editor.primary_cursor().head, 0);

    fixture.host.request_fill(TopAnchor { source_byte: 99, ..TopAnchor::default() }).unwrap();
    assert!(fixture.update(PrepareFault::None).failure.is_some());
    assert!(!fixture.host.needs_source(), "a failure is not retried by itself");
    fixture.host.cancel_steps(CancelReason::Escape);
    assert!(fixture.host.needs_source());
    fixture.finish();
}

#[test]
fn wrap_host_a_step_the_busy_worker_refused_is_answered_once_by_the_next_page() {
    let mut fixture = Fixture::new("abcdefghijklmnop", 4, 2, 0);
    fixture.publish();
    fixture.host.hit(&mut fixture.editor, 1, 0, false).unwrap();
    fixture.host.request_fill(TopAnchor { source_byte: 4, ..TopAnchor::default() }).unwrap();
    let (gate, entered) = fixture.source.block_next();
    fixture.drive();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    fixture.host.navigate(VisualMotion::Down, 1, false).unwrap();
    assert!(!fixture.host.answer_steps(&mut fixture.editor), "row 2 is not on screen yet");
    fixture.drive();
    assert!(fixture.host.active.is_none(), "the worker is busy with the page");
    gate.release();
    assert!(fixture.publish().relative_id.is_none());
    assert!(fixture.host.answer_steps(&mut fixture.editor));
    assert_eq!((fixture.editor.primary_cursor().head, fixture.host.pending_inputs()), (8, 0));
    // The queue works on as before.
    fixture.host.navigate(VisualMotion::Down, 1, false).unwrap();
    fixture.publish();
    assert_eq!(fixture.editor.primary_cursor().head, 12);
    fixture.finish();
}

#[test]
fn wrap_host_a_cancelled_first_page_is_asked_for_again() {
    let mut fixture = Fixture::new("abcdefghijklmnop", 4, 2, 0);
    fixture.host.cancel(CancelReason::GeometryChanged);
    assert!(!fixture.host.needs_source());
    fixture.sync();
    assert!(fixture.host.needs_source(), "the same window needs its page after all");
    fixture.publish();
    fixture.finish();
}

#[test]
fn wrap_host_a_scroll_step_does_not_hold_up_typing_and_a_motion_does() {
    let mut fixture = Fixture::new("abcdefghijklmnopqrstuvwx", 4, 2, 0);
    fixture.publish();
    fixture.host.scroll(1).unwrap();
    assert_eq!(fixture.host.mutation_gate(), MutationGate::Allowed);
    assert!(fixture.host.page_moving());
    fixture
        .editor
        .execute("edit.insert", &crate::CommandArgs { text: Some("z".into()), ..Default::default() }, 1)
        .unwrap();
    fixture.edited();
    assert!(!fixture.host.page_moving(), "the step was for the text before the letter");
    fixture.publish();
    fixture.host.navigate(VisualMotion::PageDown, 2, false).unwrap();
    assert!(!fixture.host.answer_steps(&mut fixture.editor), "that row is not on screen");
    assert_eq!(fixture.host.mutation_gate(), MutationGate::RefusedPending);
    let update = fixture.host.drain(Some(&mut fixture.editor)).continued();
    assert!(update.publication.is_none() && update.failure.is_none());
    fixture.publish();
    assert_eq!(fixture.host.mutation_gate(), MutationGate::Allowed);
    fixture.finish();
}
