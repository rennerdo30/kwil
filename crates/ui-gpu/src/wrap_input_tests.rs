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
        app.wrap.queue.is_empty() && (!app.wrap_owns_text() || !app.wrap_waiting())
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
        self.button(ElementState::Pressed);
        self.button(ElementState::Released);
        self.app.mods = ModifiersState::empty();
        self.app.click_count.clear();
    }
    fn button(&mut self, state: ElementState) {
        self.app.mouse_button(None, state, MouseButton::Left);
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
    /// What an input method does: a preview first, then the finished text.
    fn compose(&mut self, text: &str) {
        self.app.ime_preedit(text);
        self.app.ime_preedit("");
        self.app.composed(text.into());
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
    // Escape comes after what was typed before it, and loses nothing.
    window.letter("e");
    window.click(0, 0, ModifiersState::empty());
    window.letter("f");
    window.key(&Key::Named(NamedKey::Escape), ModifiersState::empty());
    window.settle();
    assert_eq!(window.text(), "fcone two dethree\nfabour five six\nseven");
    assert!(window.app.wrap_page().is_some());
    stop_live(&mut window.app);
}

/// Lines of 27 to 29 bytes.
fn wrapping_lines(lines: usize) -> String {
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
    let text = wrapping_lines(60);
    let mut window = Window::new(&text, true, 12, 6);
    let lent = lend(&window, 2048);
    geometry(&mut window.app, 14, 8);
    window.app.apply(Damage::default());
    // Aimed at rows that never come: not carried out somewhere else.
    window.click(3, 4, none);
    window.letter("z");
    window.settle();
    assert_eq!((window.text(), window.cursors()), (format!("z{text}"), vec![(1, 1)]));
    window.key(&Key::Named(NamedKey::Backspace), none);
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
    assert_eq!(window.app.view.notice(), "", "it does not say so any more");
    assert!(window.painted().full);
    window.settle();
    assert_eq!(window.text(), edited.replacen("line y3", "line yw3", 1));
    assert!(window.app.wrap_page().unwrap().rows().len() == 8);
    stop_live(&mut window.app);
}

#[test]
fn a_letter_after_which_no_page_fits_leaves_the_same_lines_on_screen() {
    let mut window = Window::new(&wrapping_lines(60), true, 14, 6);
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
fn every_tab_shows_its_text_after_wrapping_has_failed_for_good() {
    let mut window = Window::new("the first text", true, 8, 6);
    let first = window.app.view.active_id();
    window.app.wrap.exception.drain = Some(WrapHostDrainFailure {
        error: WrapError::Closed,
        update: Default::default(),
        owner: None,
        permit: None,
        prepared: None,
    });
    for text in ["", "the second text"] {
        if !text.is_empty() {
            window.app.view.file_command("file.new").unwrap();
            let args = CommandArgs { text: Some(text.into()), ..Default::default() };
            window.app.view.execute("edit.insert", &args, 1).unwrap();
        }
        window.app.sync_file_ui();
        window.app.apply(Damage::default());
        assert!(!window.app.wrap_owns_text());
        assert_eq!(window.app.view.line(0).map(<[u8]>::to_vec), Some(window.text().into_bytes()));
        assert_eq!(window.app.view.notice(), "Shown without word wrap: something went wrong");
    }
    window.app.view.activate(first);
    window.app.apply(Damage::default());
    assert_eq!(window.app.view.line(0), Some(&b"the first text"[..]));
    window.app.wrap.exception.drain = None;
    stop_live(&mut window.app);
}

#[test]
fn some_text_is_on_screen_whatever_memory_is_left() {
    let text = wrapping_lines(60);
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
    let mut window = Window::new(&wrapping_lines(20), true, MAX_COLUMNS + 10, 6);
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

const NONE: ModifiersState = ModifiersState::empty();
const SHIFT: ModifiersState = ModifiersState::SHIFT;
const PAGE_DOWN: Key = Key::Named(NamedKey::PageDown);
const DOWN: Key = Key::Named(NamedKey::ArrowDown);
const ESCAPE: Key = Key::Named(NamedKey::Escape);

fn numbered(lines: usize) -> String {
    (0..lines).map(|line| format!("line number {line:02}")).collect::<Vec<_>>().join("\n")
}

#[test]
fn waiting_keys_keep_their_own_modifiers() {
    // The same keys with a pause after each one, and in one go.
    let mut ends = Vec::new();
    for pause in [true, false] {
        let mut window = Window::new(&numbered(60), true, 20, 8);
        for _ in 0..3 {
            window.key(&PAGE_DOWN, SHIFT);
            if pause {
                window.settle();
            }
        }
        window.settle();
        let selected = window.cursors();
        window.key(&PAGE_DOWN, NONE);
        window.key(&Key::Named(NamedKey::ArrowRight), NONE);
        window.key(&Key::Named(NamedKey::ArrowRight), NONE);
        window.letter("a");
        // Shift is down for the next capital letter when these are carried out.
        window.app.mods = if pause { NONE } else { SHIFT };
        window.settle();
        window.app.mods = NONE;
        ends.push((selected, window.text(), window.cursors()));
        stop_live(&mut window.app);
    }
    assert!(ends[0].0[0].0 == 0 && ends[0].0[0].1 > 100, "three pages are selected: {:?}", ends[0].0);
    assert_eq!(ends[0], ends[1]);
    assert!(ends[1].1.contains("liane number"));
}

#[test]
fn commands_wait_behind_what_was_typed_before_them() {
    let mut window = Window::new(&numbered(60), true, 20, 8);
    let first = window.app.view.active_id();
    window.key(&PAGE_DOWN, NONE);
    window.letter("Q");
    window.app.run_menu_command(None, "file.new");
    window.letter("R");
    window.app.edit(input::Action::Command("edit.undo"));
    window.letter("S");
    assert_eq!(window.app.view.active_id(), first, "the new tab waits for its turn too");
    window.settle();
    assert_ne!(window.app.view.active_id(), first);
    assert_eq!(window.text(), "S", "typed after the new tab was asked for");
    window.app.view.activate(first);
    assert_eq!(window.text().matches('Q').count(), 1);
    assert!(!window.text().contains(['R', 'S']));
    // Saving takes the letter with it, and closing asks about it.
    window.app.apply(Damage::default());
    window.settle();
    window.key(&PAGE_DOWN, NONE);
    window.letter("T");
    window.app.edit(input::Action::Command("file.close"));
    assert!(!window.text().contains('T') && window.app.view.file_prompt().is_none());
    window.settle();
    assert!(window.text().contains('T') && window.app.view.active_id() == first);
    assert!(window.app.view.close_pending() || window.app.view.file_prompt().is_some(), "unsaved text is asked about");
    stop_live(&mut window.app);
}

#[test]
fn letters_stay_with_their_document_when_another_one_comes_to_the_front() {
    let mut window = Window::new(&numbered(60), true, 20, 8);
    let first = window.app.view.active_id();
    window.key(&PAGE_DOWN, NONE);
    window.letter("Q");
    window.key(&Key::Named(NamedKey::Enter), NONE);
    window.compose("\u{65e5}");
    window.key(&Key::Named(NamedKey::Shift), SHIFT);
    window.letter("R");
    window.key(&Key::Named(NamedKey::ArrowLeft), NONE);
    window.key(&Key::Named(NamedKey::Backspace), NONE);
    window.key(&DOWN, NONE);
    window.key(&Key::Named(NamedKey::Backspace), NONE);
    window.letter("T");
    // As when another program opens a file in this window.
    window.app.view.file_command("file.new").unwrap();
    window.app.apply(Damage::default());
    window.letter("S");
    window.settle();
    assert_eq!(window.text(), "S");
    window.app.view.activate(first);
    // The step to another row is lost, and nothing behind it touches this one.
    assert!(window.text().starts_with("Q\nRline number 00"), "{:?}", window.text().get(..40));
    window.app.apply(Damage::default());
    window.settle();
    stop_live(&mut window.app);
}

#[test]
fn a_comparison_that_opens_by_itself_leaves_the_letters_in_their_text() {
    let mut window = Window::new(&numbered(60), true, 20, 8);
    window.key(&PAGE_DOWN, NONE);
    window.letter("Q");
    window.app.view.compare.open = true;
    window.app.apply(Damage::default());
    window.settle();
    assert_eq!(window.text().matches('Q').count(), 1);
    assert!(window.app.view.notice().starts_with("Your last keys went to "), "{}", window.app.view.notice());
    window.app.view.compare.open = false;
    window.app.apply(Damage::default());
    window.settle();
    stop_live(&mut window.app);
}

#[test]
fn waiting_keys_survive_the_start_of_a_composition() {
    for escape in [false, true] {
        let mut window = Window::new(&numbered(60), true, 20, 8);
        window.key(&PAGE_DOWN, NONE);
        window.letter("Q");
        window.key(&Key::Named(NamedKey::Enter), NONE);
        if escape {
            window.key(&ESCAPE, NONE);
        }
        window.app.ime_preedit("n");
        window.settle();
        assert!(window.app.composing, "the composition goes on");
        assert!(window.text().contains("\nQ\nline number"), "{}", window.text());
        window.app.ime_preedit("ni");
        window.app.ime_preedit("");
        window.app.composed("\u{65e5}".into());
        window.settle();
        assert!(window.text().contains("\nQ\n\u{65e5}line number"), "{}", window.app.view.notice());
        stop_live(&mut window.app);
    }
}

#[test]
fn a_full_queue_still_takes_escape_and_closing() {
    for close in [false, true] {
        let mut window = Window::new(&numbered(60), true, 20, 8);
        window.key(&PAGE_DOWN, NONE);
        for _ in 0..260 {
            window.letter("q");
        }
        assert!(window.app.view.notice().starts_with("Still wrapping"), "more letters are refused with a message");
        for _ in 0..2 {
            assert!(!window.text().contains('q'));
            if close {
                window.app.request_close(None, false);
            } else {
                window.key(&ESCAPE, NONE);
            }
        }
        assert_eq!(window.text().matches('q').count(), 256);
        assert_eq!(window.app.view.close_pending(), close);
        stop_live(&mut window.app);
    }
}

#[test]
fn a_drag_that_begins_before_the_page_follows_the_pointer() {
    for released_early in [true, false] {
        let mut window = Window::new(&numbered(60), true, 20, 8);
        window.letter("x");
        window.at(2, 3);
        window.button(ElementState::Pressed);
        window.at(4, 6);
        if released_early {
            window.button(ElementState::Released);
        }
        window.settle();
        if !released_early {
            window.button(ElementState::Released);
        }
        // Rows of 15 bytes, and the letter in the first one.
        assert_eq!(window.cursors(), [(1 + 2 * 15 + 3, 1 + 4 * 15 + 6)], "released early: {released_early}");
        assert!(!window.app.selecting);
        stop_live(&mut window.app);
    }
}

#[test]
fn a_letter_behind_the_command_for_the_settings_goes_to_the_settings() {
    use kwil_view_model::settings_session::SettingsSession;
    let folder = std::env::temp_dir().join(format!("kwil-waiting-settings-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut window = Window::new(&numbered(60), true, 20, 8);
    window.key(&PAGE_DOWN, NONE);
    window.letter("Q");
    // What a waiting Ctrl+Comma does before the letter has its turn.
    let mut panel = SettingsSession::start(folder.join("settings.toml"), std::sync::Arc::new(|| {})).unwrap();
    panel.open();
    window.app.settings_panel = Some(panel);
    window.settle();
    assert!(!window.text().contains('Q'));
    stop_live(&mut window.app);
    let panel = window.app.settings_panel.take().unwrap();
    assert_eq!(panel.field_text(), Some("Q"));
    drop(panel);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn composed_text_and_formatting_wait_in_the_order_they_came() {
    let mut window = Window::new(&numbered(60), true, 20, 8);
    window.key(&PAGE_DOWN, NONE);
    let row = window.app.wrap_page().unwrap().rows().len();
    window.compose("\u{65e5}\u{672c}");
    window.letter("x");
    window.app.edit(input::Action::Command("edit.formatDocument"));
    window.letter("y");
    assert!(!window.text().contains(['\u{65e5}', 'x', 'y']), "nothing lands on the old caret");
    assert!(!window.app.view.notice().starts_with("Format"), "{}", window.app.view.notice());
    window.settle();
    assert!(window.text().contains(&format!("\n\u{65e5}\u{672c}xyline number {row:02}")), "{}", window.text());
    assert!(window.app.view.notice().starts_with("Format"), "its turn came: {}", window.app.view.notice());
    stop_live(&mut window.app);
}

#[test]
fn typing_gets_through_when_a_page_fails() {
    let mut window = Window::new(&numbered(60), true, 20, 8);
    let budget = window.app.wrap.budget().clone();
    let lent = budget.reserve_metadata(MAX_SESSION_BYTES - budget.retained_bytes() - 40_000).unwrap();
    window.letter("a");
    window.click(3, 2, NONE);
    window.letter("b");
    window.key(&DOWN, NONE);
    window.letter("c");
    let failed = |app: &App| app.wrap.shared.as_ref().is_some_and(|host| host.page_failed());
    until(&mut window.app, &window.wakes, |app| app.wrap.queue.is_empty() && failed(app));
    for letter in ["d", "e", "f"] {
        window.letter(letter);
    }
    until(&mut window.app, &window.wakes, |app| app.wrap.queue.is_empty() && failed(app));
    // The click is given up. The step goes to the next line of the text, which
    // is shown without word wrap now.
    assert!(window.text().starts_with("abline number 00\nlicdefne number 01"), "{:?}", window.text().get(..40));
    drop(lent);
    window.letter("g");
    until(&mut window.app, &window.wakes, |app| app.wrap_page().is_some());
    assert!(window.app.wrap_owns_text() && window.text().contains("\nlicdefgne number 01"));
    stop_live(&mut window.app);
}

#[test]
fn a_click_ends_the_jump_to_the_caret_before_it() {
    let mut window = Window::new(&numbered(200), true, 20, 8);
    window.key(&Key::Named(NamedKey::End), ModifiersState::CONTROL);
    window.click(3, 2, NONE);
    let caret = window.cursors();
    assert_eq!(caret, [(3 * 15 + 2, 3 * 15 + 2)]);
    // A page that was on its way for the old caret must not come any more.
    window.letter("x");
    window.settle();
    assert_eq!(window.app.wrap_page().unwrap().rows()[0].logical_line, 0);
    window.key(&Key::Named(NamedKey::End), ModifiersState::CONTROL);
    window.click(2, 2, NONE);
    let quiet = std::time::Duration::from_millis(200);
    while let Ok(event) = window.wakes.recv_timeout(quiet) {
        assert!(matches!(event, UserEvent::WrapReady));
        window.app.wrap_ready();
    }
    assert_eq!(window.app.wrap_page().unwrap().rows()[0].logical_line, 0);
    assert_eq!(window.cursors(), [(2 * 15 + 2, 2 * 15 + 2)]);
    stop_live(&mut window.app);
}

#[test]
fn escape_leaves_the_insert_mode_of_vim_after_the_waiting_letters() {
    use kwil_core_commands::{Mode, Preset, keymap::KeymapEngine};
    let mut window = Window::new(&numbered(60), true, 20, 8);
    window.app.settings.keymap = Preset::Vim;
    window.app.keys = Some(KeymapEngine::new(Preset::Vim, &[]).unwrap());
    window.app.view.set_editor_settings(&window.app.settings);
    let mode = |window: &Window| window.app.keys.as_ref().unwrap().mode();
    window.letter("i");
    assert_eq!(mode(&window), Mode::Insert);
    window.key(&PAGE_DOWN, NONE);
    window.letter("a");
    window.letter("b");
    window.key(&ESCAPE, NONE);
    window.settle();
    assert_eq!(mode(&window), Mode::Normal);
    assert!(window.text().contains("\nabline number"), "{}", window.text());
    // Without a letter it leaves the mode as well.
    window.letter("i");
    window.key(&PAGE_DOWN, NONE);
    window.key(&ESCAPE, NONE);
    window.settle();
    assert_eq!(mode(&window), Mode::Normal);
    stop_live(&mut window.app);
}

#[test]
fn a_second_escape_or_close_does_not_wait() {
    for close in [false, true] {
        let mut window = Window::new(&numbered(60), true, 20, 8);
        window.key(&PAGE_DOWN, NONE);
        window.letter("Q");
        for _ in 0..2 {
            assert!(!window.text().contains('Q'));
            if close {
                window.app.request_close(None, false);
            } else {
                window.key(&ESCAPE, NONE);
            }
        }
        assert!(window.text().starts_with("Qline"), "the step is dropped, the letter is not");
        assert!(window.app.wrap.queue.is_empty());
        assert_eq!(window.app.view.close_pending(), close, "unsaved text is asked about");
        stop_live(&mut window.app);
    }
}

#[test]
fn a_dialog_holds_the_waiting_letters_until_it_is_closed() {
    if !crate::file_dialog::native_supported() {
        return; // the prompt in the window takes keys itself
    }
    let mut window = Window::new(&numbered(60), true, 20, 8);
    window.key(&PAGE_DOWN, NONE);
    window.letter("Q");
    window.app.view.file_command("file.saveAs").unwrap();
    window.letter("R");
    assert!(window.app.file_modal());
    until(&mut window.app, &window.wakes, |app| !app.wrap_waiting());
    assert!(!window.text().contains('Q') && !window.app.wrap.queue.is_empty());
    window.app.view.cancel_file_prompt();
    window.app.wrap_run_waiting(None);
    assert!(window.app.wrap.queue.is_empty());
    assert_eq!(window.text().matches('Q').count(), 1);
    assert!(!window.text().contains('R'), "the dialog had the R");
    window.settle();
    stop_live(&mut window.app);
}

#[test]
fn clicks_that_waited_count_with_the_time_they_came() {
    for (pause, selected) in [(0, true), (600, false)] {
        let mut window = Window::new("one two three\nfour five six\nseven", true, 20, 6);
        window.letter("x");
        window.at(1, 6);
        for click in 0..2 {
            if click == 1 {
                std::thread::sleep(std::time::Duration::from_millis(pause));
            }
            window.button(ElementState::Pressed);
            window.button(ElementState::Released);
        }
        assert!(window.app.wrap.queue.has_press(MouseButton::Left));
        window.settle();
        let (anchor, head) = window.cursors()[0];
        assert_eq!(anchor != head, selected, "{pause} ms between the clicks: {anchor}..{head}");
        stop_live(&mut window.app);
    }
}

#[test]
fn input_in_one_go_ends_where_the_same_input_with_pauses_does() {
    let pieces =
        ["a", "word ", "two words ", "\t", "\n", "\n\n", "\u{65e5}", "e\u{301}", "a_long_word_without_a_break", "("];
    for seed in 1..=60u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let text: String = (0..80).map(|_| pieces[random.below(pieces.len())]).collect();
        let (columns, rows) = ([6, 13, 22][random.below(3)], [3, 5, 8][random.below(3)]);
        let mut fast = Window::new(&text, true, columns, rows);
        let mut slow = Window::new(&text, true, columns, rows);
        let mut log = Vec::new();
        for _ in 0..30 {
            let vertical = [NamedKey::ArrowUp, NamedKey::ArrowDown, NamedKey::PageUp, NamedKey::PageDown];
            let shift = [NONE, SHIFT][random.below(2)];
            let (key, mods) = match random.below(12) {
                0..=3 => (Key::Character(["x", "y", "\u{65e5}", "("][random.below(4)].into()), NONE),
                4 => (Key::Named(NamedKey::Enter), NONE),
                5 => (Key::Named(NamedKey::Backspace), NONE),
                6 => (Key::Named(NamedKey::ArrowLeft), shift),
                7 => (Key::Named(NamedKey::ArrowRight), shift),
                8..=10 => (Key::Named(vertical[random.below(4)]), shift),
                _ => (Key::Character("z".into()), ModifiersState::CONTROL),
            };
            log.push((key.clone(), mods));
            fast.key(&key, mods);
            slow.key(&key, mods);
            slow.settle();
        }
        fast.settle();
        assert_eq!(fast.text(), slow.text(), "seed {seed} {columns}x{rows}: {log:?}");
        assert_eq!(fast.cursors(), slow.cursors(), "seed {seed} {columns}x{rows}: {log:?}");
        stop_live(&mut fast.app);
        stop_live(&mut slow.app);
    }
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
