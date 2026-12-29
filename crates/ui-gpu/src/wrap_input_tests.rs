//! The wrapped window with its real worker: input before a page is ready, and
//! the same clicks and keys as in the view without word wrap.
use super::tests::{geometry, stop_live, until};
use super::*;
use kwil_view_model::visual_rows::{MAX_COLUMNS, MAX_SESSION_BYTES};
use std::sync::mpsc::Receiver;
use winit::keyboard::ModifiersState;

const CH: usize = 16;
const CW: usize = 8;

struct Window {
    app: App,
    wakes: Receiver<UserEvent>,
}
impl Window {
    fn new(text: &str, word_wrap: bool, columns: usize, rows: usize) -> Self {
        let (mut app, wakes) = crate::search_ui::host_dispatch_tests::host(text);
        app.settings.editor.word_wrap = word_wrap;
        app.view.set_editor_settings(&app.settings);
        geometry(&mut app, columns, rows);
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.apply(Damage::default());
        let mut window = Self { app, wakes };
        window.settle();
        window
    }
    fn resting(app: &App) -> bool {
        !app.wrap_owns_text() || (!app.wrap_waiting() && app.wrap.waiting.is_empty())
    }
    fn settle(&mut self) {
        until(&mut self.app, &self.wakes, Self::resting);
    }
    fn at(&mut self, row: usize, cell: usize) {
        let body = self.app.body_area();
        self.app.pointer = (body.x + self.app.text_start_px(CW) + cell * CW + 1, body.y + row * CH + 1);
    }
    fn click(&mut self, row: usize, cell: usize, mods: ModifiersState) {
        self.at(row, cell);
        self.app.mods = mods;
        self.app.text_press();
        self.app.text_release();
        self.app.mods = ModifiersState::empty();
        self.app.click_count.clear();
    }
    fn key(&mut self, key: &Key, mods: ModifiersState) {
        self.app.mods = mods;
        let text = match key {
            Key::Character(text) if mods.is_empty() => Some(text.as_str()),
            _ => None,
        };
        self.app.key_after_settings(None, &HostKey { logical_key: key.clone(), text, repeat: false });
        self.app.mods = ModifiersState::empty();
    }
    fn letter(&mut self, text: &str) {
        self.key(&Key::Character(text.into()), ModifiersState::empty());
    }
    fn text(&self) -> String {
        let mut bytes = Vec::new();
        self.app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn cursors(&self) -> Vec<(u64, u64)> {
        self.app.view.editor().unwrap().cursors().iter().map(|cursor| (cursor.anchor, cursor.head)).collect()
    }
    fn top(&self) -> u64 {
        self.app.wrap_page().unwrap().anchor.source_byte
    }
    /// Rows waiting to be painted since the last call.
    fn painted(&mut self) -> Damage {
        let mut damage = std::mem::take(&mut self.app.pending);
        damage.rows.sort_unstable();
        damage.rows.dedup();
        damage
    }
    /// Row and cell of a byte in the view without word wrap.
    fn plain_cell(&self, byte: u64) -> (usize, usize) {
        let view = &self.app.view;
        let (line, _) = view.editor().unwrap().byte_position(byte).unwrap();
        let row = line as usize;
        let start = view.line_source(row).unwrap().start;
        let tab = usize::from(self.app.settings.editor.tab_size);
        let cells = text::cells(view.line(row).unwrap(), self.app.columns() as usize, tab);
        let column = cells.iter().find(|cell| start + cell.bytes.start as u64 >= byte);
        (row, column.map_or_else(|| cells.last().map_or(0, |cell| cell.column + cell.width), |cell| cell.column))
    }
}

struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

const TEXT: &str = "fn main() {\r\n\tlet 日本語 = \"wide words that wrap over rows\";\r\n\r\n    // e\u{301}\u{301} and more and more\r\n}\r\n\
                    a_very_long_word_without_any_break_at_all_that_is_cut\r\nmiddle line with words\r\n\tx\ty\r\n\r\nlast words";

#[test]
fn random_clicks_and_keys_end_at_the_same_places_as_without_word_wrap() {
    for seed in 1..=6u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut wrapped = Window::new(TEXT, true, 13, 7);
        let mut plain = Window::new(TEXT, false, 400, 60);
        let (none, shift, ctrl, alt) =
            (ModifiersState::empty(), ModifiersState::SHIFT, ModifiersState::CONTROL, ModifiersState::ALT);
        for number in 0..150 {
            let before = wrapped.text();
            let mut typed = false;
            let step = match random.below(10) {
                0..=2 => {
                    let mods = [none, none, shift, alt][random.below(4)];
                    let page = wrapped.app.wrap_page().unwrap();
                    let (row, cell) = (random.below(page.rows().len()), random.below(13));
                    let byte = page.hit_test(row, cell).unwrap().byte;
                    let top = wrapped.top();
                    wrapped.click(row, cell, mods);
                    assert_eq!(wrapped.top(), top, "a click never scrolls");
                    let (row, column) = plain.plain_cell(byte);
                    plain.click(row, column, mods);
                    format!("click at {byte} with {mods:?}")
                }
                3 => {
                    // Rows are different ones there, so this view follows.
                    let key = [NamedKey::ArrowDown, NamedKey::ArrowUp, NamedKey::PageDown, NamedKey::PageUp];
                    let (key, mods) = (Key::Named(key[random.below(4)]), [none, shift][random.below(2)]);
                    wrapped.key(&key, mods);
                    if random.below(2) == 0 {
                        wrapped.app.wrap_wheel(random.below(9) as i64 - 4, 0);
                    }
                    wrapped.settle();
                    let editor = wrapped.app.view.editor().unwrap();
                    let (cursors, primary) = (editor.cursors().to_vec(), editor.primary_index());
                    plain.app.view.editor_mut().unwrap().set_cursors(cursors, primary).unwrap();
                    plain.app.apply(Damage::default());
                    format!("{key:?} with {mods:?}")
                }
                _ => {
                    // One to four keys; the worker answers after the last one.
                    let keys: Vec<_> = (0..1 + random.below(4))
                        .map(|_| match random.below(14) {
                            0..=2 => (Key::Character(["x", "z", "日", "(", ")", "\""][random.below(6)].into()), none),
                            3 => (Key::Named(NamedKey::Space), none),
                            4 => (Key::Named(NamedKey::Enter), none),
                            5 => (Key::Named(NamedKey::Backspace), none),
                            6 => (Key::Named(NamedKey::Delete), none),
                            7 => (Key::Named(NamedKey::ArrowLeft), [none, shift, ctrl][random.below(3)]),
                            8 => (Key::Named(NamedKey::ArrowRight), [none, shift, ctrl][random.below(3)]),
                            9 => (Key::Named(NamedKey::Home), [none, shift][random.below(2)]),
                            10 => (Key::Named(NamedKey::End), [none, shift][random.below(2)]),
                            11 => (Key::Named(NamedKey::Escape), none),
                            12 => (Key::Named(NamedKey::Home), ctrl),
                            _ => (Key::Named(NamedKey::End), ctrl),
                        })
                        .collect();
                    for (key, mods) in &keys {
                        typed |= matches!(
                            key,
                            Key::Character(_)
                                | Key::Named(
                                    NamedKey::Space | NamedKey::Enter | NamedKey::Backspace | NamedKey::Delete
                                )
                        );
                        wrapped.key(key, *mods);
                        plain.key(key, *mods);
                    }
                    format!("{keys:?}")
                }
            };
            wrapped.settle();
            let step = format!("seed {seed}, step {number}: {step}");
            assert_eq!(wrapped.text(), plain.text(), "{step}");
            assert_eq!(wrapped.cursors(), plain.cursors(), "{step}");
            assert!(typed || wrapped.text() == before, "{step} changed the text");
            assert!(wrapped.app.wrap_page().is_some(), "{step} left an empty window");
            let notice = wrapped.app.view.notice();
            assert!(!notice.contains("Couldn't") && !notice.contains("couldn't"), "{step}: {notice}");
        }
        stop_live(&mut wrapped.app);
    }
}

#[test]
fn input_before_the_page_is_ready_is_carried_out_in_its_order() {
    let mut window = Window::new("one two three\nfour five six\nseven", true, 8, 6);
    window.click(2, 1, ModifiersState::empty());
    assert_eq!(window.cursors(), [(15, 15)]);
    window.letter("a");
    window.letter("b");
    assert!(window.app.wrap_page().is_none(), "the page of the new text is not there yet");
    window.click(0, 0, ModifiersState::empty());
    window.letter("c");
    window.key(&Key::Named(NamedKey::ArrowDown), ModifiersState::empty());
    window.letter("d");
    window.settle();
    assert_eq!(window.text(), "cone two dthree\nfabour five six\nseven", "{:?}", window.cursors());
    assert_eq!(window.app.view.notice(), "");
    // Escape drops what waits, and nothing else.
    window.letter("e");
    window.click(0, 0, ModifiersState::empty());
    window.letter("f");
    window.key(&Key::Named(NamedKey::Escape), ModifiersState::empty());
    window.settle();
    assert_eq!(window.text(), "cone two dethree\nfabour five six\nseven");
    assert!(window.app.wrap_page().is_some());
    stop_live(&mut window.app);
}

/// Lines of 27 to 29 bytes.
fn numbered(lines: usize) -> String {
    (0..lines).map(|line| format!("line {line} with words that wrap\n")).collect()
}

/// Leaves this much of the memory that all parts of the application share.
fn lend(window: &Window, left: usize) -> kwil_view_model::visual_rows::MetadataReservation {
    let budget = window.app.wrap.budget();
    budget.reserve_metadata(MAX_SESSION_BYTES - budget.retained_bytes() - left).unwrap()
}

#[test]
fn text_whose_page_cannot_be_built_is_shown_and_edited_without_word_wrap() {
    let none = ModifiersState::empty();
    let text = numbered(60);
    let mut window = Window::new(&text, true, 12, 6);
    let lent = lend(&window, 2048);
    geometry(&mut window.app, 14, 8);
    window.app.apply(Damage::default());
    // Aimed at rows that never come: not carried out somewhere else.
    window.click(3, 4, none);
    window.letter("z");
    window.settle();
    assert_eq!((window.text(), window.cursors()), (text.clone(), vec![(0, 0)]));
    assert!(!window.app.wrap_owns_text());
    assert_eq!(window.app.view.line(0), Some(&b"line 0 with words that wrap"[..]));
    assert_eq!(window.app.view.notice(), "Shown without word wrap: there is too much text for one screen");
    assert!(window.painted().full);
    // The text behaves as it does without word wrap.
    window.key(&Key::Named(NamedKey::ArrowDown), none);
    window.letter("x");
    window.click(3, 5, none);
    window.letter("y");
    window.settle();
    let edited = text.replacen("line 1", "xline 1", 1).replacen("line 3", "line y3", 1);
    assert_eq!(window.text(), edited);
    assert!(!window.app.wrap_owns_text() && window.app.view.line(0).is_some());
    // With the memory back, the next letter brings the wrapped rows.
    drop(lent);
    window.painted();
    window.letter("w");
    until(&mut window.app, &window.wakes, |app| app.wrap_page().is_some());
    assert!(window.app.wrap_owns_text() && window.app.view.line(0).is_none());
    assert!(window.painted().full);
    window.settle();
    assert_eq!(window.text(), edited.replacen("line y3", "line yw3", 1));
    assert!(window.app.wrap_page().unwrap().rows().len() == 8);
    stop_live(&mut window.app);
}

#[test]
fn a_letter_after_which_no_page_fits_leaves_the_same_lines_on_screen() {
    let mut window = Window::new(&numbered(60), true, 14, 6);
    let at = window.text().find("line 30").unwrap() as u64;
    window.app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(at)], 0).unwrap();
    window.app.keep_caret_visible();
    window.app.apply(Damage::default());
    let first = |app: &App| app.wrap_page().map_or(0, |page| page.rows()[0].logical_line);
    until(&mut window.app, &window.wakes, |app| first(app) > 20);
    let first = first(&window.app);
    let _lent = lend(&window, 2048);
    window.letter("x");
    until(&mut window.app, &window.wakes, |app| !app.wrap_owns_text());
    assert_eq!(window.app.view.top(), first);
    assert!(window.text().contains("\nxline 30"));
    let row = (30 - first) as usize;
    assert_eq!(window.app.view.line(row), Some(&b"xline 30 with words that wrap"[..]));
    stop_live(&mut window.app);
}

#[test]
fn some_text_is_on_screen_whatever_memory_is_left() {
    let text = numbered(60);
    let mut shown = [0; 2];
    for left in (1..=321).step_by(16) {
        let mut window = Window::new(&text, true, 12, 6);
        let _lent = lend(&window, left * 1024);
        geometry(&mut window.app, 30, 9);
        window.app.apply(Damage::default());
        window.settle();
        let wrapped = window.app.wrap_owns_text();
        if wrapped {
            assert_eq!(window.app.wrap_page().unwrap().rows().len(), 9, "{left} KB");
        } else {
            assert!(window.app.view.line(8).is_some_and(|line| !line.is_empty()), "{left} KB");
        }
        shown[usize::from(wrapped)] += 1;
        stop_live(&mut window.app);
    }
    assert!(shown.iter().all(|count| *count > 2), "both happen: {shown:?}");
}

#[test]
fn a_window_too_wide_to_wrap_shows_the_text_and_wraps_it_when_it_is_smaller() {
    let mut window = Window::new(&numbered(20), true, MAX_COLUMNS + 10, 6);
    assert!(!window.app.wrap_owns_text());
    assert_eq!(window.app.view.line(1), Some(&b"line 1 with words that wrap"[..]));
    assert!(window.app.view.notice().starts_with("Shown without word wrap: "));
    window.letter("x");
    assert!(window.text().starts_with("xline 0"));
    geometry(&mut window.app, 20, 6);
    window.app.apply(Damage::default());
    until(&mut window.app, &window.wakes, |app| app.wrap_page().is_some());
    assert!(window.app.wrap_owns_text());
    // Without word wrap there is nothing to come back from.
    window.app.settings.editor.word_wrap = false;
    window.app.view.set_editor_settings(&window.app.settings);
    window.app.apply(Damage::default());
    assert!(window.app.view.line(0).is_some());
    stop_live(&mut window.app);
}

#[test]
fn escape_after_a_letter_keeps_the_text_on_screen() {
    let mut window = Window::new("one two three\nfour", true, 8, 5);
    window.painted();
    window.letter("x");
    window.key(&Key::Named(NamedKey::Escape), ModifiersState::empty());
    window.settle();
    assert_eq!(window.text(), "xone two three\nfour");
    assert_eq!(window.app.wrap_page().unwrap().rows().len(), 3);
    stop_live(&mut window.app);
}

#[test]
fn a_letter_a_click_and_an_arrow_paint_only_their_rows_and_never_scroll() {
    let text = (0..60).map(|n| format!("line number {n:02}")).collect::<Vec<_>>().join("\n");
    let mut window = Window::new(&text, true, 20, 8);
    assert!(window.app.wrap_wheel(20, 0));
    window.settle();
    window.click(3, 4, ModifiersState::empty());
    let top = window.top();
    window.painted();
    window.click(5, 4, ModifiersState::empty());
    assert_eq!((window.painted().rows, window.top()), (vec![3, 5], top));
    window.key(&Key::Named(NamedKey::ArrowUp), ModifiersState::empty());
    assert_eq!((window.painted().rows, window.top()), (vec![4, 5], top));
    window.click(1, 4, ModifiersState::SHIFT);
    assert_eq!((window.painted().rows, window.top()), (vec![1, 2, 3, 4], top));
    window.key(&Key::Named(NamedKey::ArrowLeft), ModifiersState::empty());
    window.painted();
    window.letter("x");
    window.settle();
    assert_eq!((window.painted(), window.top()), (Damage { rows: vec![1], status: true, ..Default::default() }, top));

    // Enter on the last row moves the page by the one row it needs.
    window.click(7, 19, ModifiersState::empty());
    window.painted();
    window.key(&Key::Named(NamedKey::Enter), ModifiersState::empty());
    window.settle();
    let damage = window.painted();
    assert_eq!((damage.scroll, damage.full), (1, false));
    assert!(damage.rows.iter().all(|row| *row >= 6), "the other rows are copied: {:?}", damage.rows);
    let page = window.app.wrap_page().unwrap();
    assert_eq!((page.rows().len(), page.rows()[7].logical_line), (8, 28));
    // And an arrow key below the page the same.
    window.key(&Key::Named(NamedKey::ArrowDown), ModifiersState::empty());
    window.settle();
    let page = window.app.wrap_page().unwrap();
    assert_eq!((page.rows()[0].logical_line, page.rows()[7].logical_line), (22, 29));
    stop_live(&mut window.app);
}

#[test]
fn a_drag_over_the_page_selects_at_once_and_double_click_selects_a_word() {
    let mut window = Window::new(&"some words in a row\n".repeat(30), true, 12, 20);
    window.at(2, 1);
    window.app.text_press();
    for row in 3..=18 {
        window.at(row, 6);
        window.app.text_drag_to();
        let page = window.app.wrap_page().unwrap();
        let cursor = window.app.view.editor().unwrap().primary_cursor();
        let rows =
            [cursor.anchor, cursor.head].map(|byte| page.source_to_screen(byte, Default::default()).unwrap().row);
        assert_eq!((rows, window.app.view.notice()), ([2, row], ""));
    }
    window.app.text_release();
    let selected = window.cursors();
    window.settle();
    assert_eq!(window.cursors(), selected);
    window.app.click_count.clear();
    window.at(0, 6);
    for clicks in [1, 2, 3] {
        window.app.text_press();
        window.app.text_release();
        let expected = [None, Some((5, 10)), Some((0, 20))][clicks - 1];
        assert!(expected.is_none_or(|word| window.cursors() == [word]), "{clicks} clicks: {:?}", window.cursors());
    }
    stop_live(&mut window.app);
}

#[test]
fn a_release_after_a_drag_at_the_edge_leaves_the_next_tab_its_first_page() {
    let mut window = Window::new(&"some words in a row\n".repeat(30), true, 12, 6);
    let body = window.app.body_area();
    window.at(1, 1);
    window.app.text_press();
    window.app.pointer.1 = body.y + body.height + 1;
    window.app.text_drag_to();
    let now = std::time::Instant::now();
    window.app.edge_scroll(now);
    window.app.edge_scroll(now + std::time::Duration::from_secs(1));
    assert!(window.app.wrap_waiting(), "a scroll step is on its way");
    window.app.view.file_command("file.new").unwrap();
    window.app.apply(Damage::default());
    // The new tab has asked for its page; it has not arrived.
    until(&mut window.app, &window.wakes, App::wrap_live);
    assert!(window.app.wrap_page().is_none());
    window.app.text_release();
    window.settle();
    assert!(window.app.wrap_page().is_some());
    window.letter("x");
    window.settle();
    assert_eq!(window.text(), "x");
    stop_live(&mut window.app);
}
