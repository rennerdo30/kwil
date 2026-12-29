//! Status-anchored language list. The shared ticket owns document identity;
//! painted rows additionally own their surface and list generation.
use super::*;
use desktop::{Colors, Field, Hits, Sizes, Surface};
use kwil_view_model::language_selection::{LanguagePicker, LanguagePickerItem};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct LanguagePickerUi {
    ticket: Option<LanguagePicker>,
    rows: Vec<LanguagePickerItem>,
    query: String,
    cursor: usize,
    selected: usize,
    first: usize,
    visible: usize,
    shown: Option<(usize, usize)>,
    hover: Option<usize>,
    generation: u64,
    painted: Option<(Surface, u64)>,
    hits: Hits<usize>,
    wheel_accum: f64,
    pub area: Option<Rect>,
    pub dirty: bool,
}

#[derive(Clone, Copy)]
enum Move {
    Previous,
    Next,
    Home,
    End,
}

impl LanguagePickerUi {
    pub fn is_open(&self) -> bool {
        self.ticket.is_some()
    }

    fn changed(&mut self) {
        self.generation = self.generation.checked_add(1).expect("language list generation exhausted");
        self.painted = None;
        self.dirty = true;
    }

    fn open(&mut self, ticket: LanguagePicker) {
        self.query.clear();
        self.cursor = 0;
        self.rows = ticket.items("").collect();
        self.selected = self.rows.iter().position(|row| row.selected).unwrap_or(0);
        self.first = 0;
        self.visible = 0;
        self.shown = None;
        self.hover = None;
        self.wheel_accum = 0.0;
        self.ticket = Some(ticket);
        self.changed();
    }

    fn refilter(&mut self) {
        let Some(ticket) = &self.ticket else { return };
        self.rows = ticket.items(&self.query).collect();
        self.selected = 0;
        self.first = 0;
        self.shown = None;
        self.hover = None;
        self.changed();
    }

    fn edit_query(&mut self, text: &str) -> bool {
        if text.is_empty() || text.chars().any(char::is_control) {
            return false;
        }
        let cursor = self.cursor.min(self.query.len());
        self.query.insert_str(cursor, text);
        self.cursor = cursor + text.len();
        self.refilter();
        true
    }

    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let prev = self.query[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(idx, _)| idx);
        self.query.replace_range(prev..self.cursor, "");
        self.cursor = prev;
        self.refilter();
        true
    }

    fn delete(&mut self) -> bool {
        if self.cursor >= self.query.len() {
            return false;
        }
        let next = self.query[self.cursor..]
            .grapheme_indices(true)
            .nth(1)
            .map_or(self.query.len(), |(idx, _)| self.cursor + idx);
        self.query.replace_range(self.cursor..next, "");
        self.refilter();
        true
    }

    fn move_cursor(&mut self, left: bool) -> bool {
        let next = if left {
            self.query[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(idx, _)| idx)
        } else if self.cursor >= self.query.len() {
            self.query.len()
        } else {
            self.query[self.cursor..]
                .grapheme_indices(true)
                .nth(1)
                .map_or(self.query.len(), |(idx, _)| self.cursor + idx)
        };
        if next == self.cursor {
            return false;
        }
        self.cursor = next;
        self.changed();
        true
    }

    fn scroll(&mut self, up: bool) -> bool {
        let visible = self.visible.max(1);
        let next = desktop::wheel(self.first, up, visible, self.rows.len());
        if next == self.first {
            return false;
        }
        self.first = next;
        self.hover = None;
        self.changed();
        true
    }

    fn scroll_rows(&mut self, delta: isize) -> bool {
        let max = self.rows.len().saturating_sub(self.visible.max(1));
        let next = self.first.saturating_add_signed(delta).min(max);
        if next == self.first {
            return false;
        }
        self.first = next;
        self.hover = None;
        self.changed();
        true
    }

    fn close(&mut self) {
        self.ticket = None;
        self.query.clear();
        self.cursor = 0;
        self.hits = Hits::default();
        self.hover = None;
        self.shown = None;
        self.wheel_accum = 0.0;
        self.changed();
    }

    fn navigate(&mut self, action: Move) -> bool {
        let last = self.rows.len().saturating_sub(1);
        let next = match action {
            Move::Previous => self.selected.saturating_sub(1),
            Move::Next => self.selected.saturating_add(1).min(last),
            Move::Home => 0,
            Move::End => last,
        };
        if next == self.selected {
            return false;
        }
        self.selected = next;
        self.hover = None;
        self.changed();
        true
    }

    fn hit(&self, pointer: (usize, usize), surface: Surface, view: &Workspace) -> Option<usize> {
        if self.painted != Some((surface, self.generation)) || !self.ticket.as_ref()?.is_current(view) {
            return None;
        }
        self.hits.at(pointer).filter(|index| *index < self.rows.len())
    }
}

/// The card grows upward from the status field. Very small windows keep the
/// keyboard list usable while refusing to record impossible pointer targets.
fn card(size: (usize, usize), anchor: Rect, m: &chrome::Metrics, count: usize) -> Option<(Rect, usize)> {
    let s = Sizes::new(m);
    let width = m.dip(320.0).min(size.0.saturating_sub(2 * s.gap));
    let bottom = anchor.y.min(size.1).saturating_sub(s.gap);
    let filter_h = s.control + s.gap;
    let fixed = s.header + filter_h + s.footer + 2 * s.hairline;
    let max_visible = bottom.saturating_sub(s.gap + fixed) / s.list_row.max(1);
    let visible = max_visible.min(10).min(count.max(1));
    if width < m.dip(180.0) || max_visible == 0 {
        return None;
    }
    let height = fixed + visible * s.list_row;
    let right = (anchor.x + anchor.w).min(size.0.saturating_sub(s.gap));
    let x = right.saturating_sub(width).max(s.gap);
    Some((Rect { x, y: bottom - height, w: width, h: height }, visible))
}

pub(super) fn draw(
    state: &mut LanguagePickerUi,
    pixels: &mut [u32],
    size: (usize, usize),
    anchor: Rect,
    font: &mut font::UiFont,
    m: &chrome::Metrics,
) -> Option<Rect> {
    state.hits = Hits::default();
    state.painted = None;
    state.area = None;
    if !state.is_open() {
        return None;
    }
    let (area, visible) = card(size, anchor, m, state.rows.len())?;
    state.area = Some(area);
    state.visible = visible;
    if state.shown != Some((state.selected, visible)) {
        state.first = desktop::reveal(state.first, state.selected, visible, state.rows.len());
        state.shown = Some((state.selected, visible));
    }
    state.first = state.first.min(state.rows.len().saturating_sub(visible));
    let c = Colors::new(&theme_ui::chrome());
    let s = Sizes::new(m);
    let stride = size.0;
    desktop::card(pixels, stride, area, &c, &s);
    let icon_sz = m.dip(16.0);
    let header = Rect { x: area.x + s.pad, y: area.y, w: area.w - 2 * s.pad, h: s.header };
    icons::draw(
        pixels,
        stride,
        icons::Icon::Text,
        ((header.x + icon_sz / 2) as f32, (header.y + header.h / 2) as f32),
        icon_sz,
        c.muted,
    );
    desktop::label(
        pixels,
        stride,
        font.title(),
        Rect { x: header.x + icon_sz + s.gap, w: header.w.saturating_sub(icon_sz + s.gap), ..header },
        "Language",
        c.fg,
    );
    let filter_rect =
        Rect { x: area.x + s.pad, y: area.y + s.header, w: area.w.saturating_sub(2 * s.pad), h: s.control };
    desktop::text_field(
        pixels,
        stride,
        font,
        filter_rect,
        Field {
            text: &state.query,
            cursor: state.cursor.min(state.query.len()),
            placeholder: "Type to filter languages",
            focused: true,
            hovered: false,
            search: true,
            clear: false,
        },
        &c,
        &s,
    );
    let list_top = filter_rect.y + filter_rect.h + s.gap;
    desktop::hline(pixels, stride, area.x, list_top, area.w, &c, &s);
    let scrolling = state.rows.len() > visible;
    let rows_w = (area.w - 2 * s.hairline).saturating_sub(if scrolling { s.thumb + s.gap } else { 0 });
    if state.rows.is_empty() {
        let empty = Rect { x: area.x + s.pad, y: list_top + s.hairline, w: area.w - 2 * s.pad, h: s.list_row };
        desktop::label(pixels, stride, font, empty, "No matching languages", c.muted);
    }
    for (index, item) in state.rows.iter().enumerate().skip(state.first).take(visible) {
        let row = Rect {
            x: area.x + s.hairline,
            y: list_top + s.hairline + (index - state.first) * s.list_row,
            w: rows_w,
            h: s.list_row,
        };
        desktop::row(
            pixels,
            stride,
            row,
            desktop::RowState::new(index == state.selected, state.hover == Some(index)),
            &c,
            &s,
        );
        state.hits.push(row, index);
        let check_x = row.x + s.pad + icon_sz / 2;
        if item.selected {
            icons::draw(
                pixels,
                stride,
                icons::Icon::Check,
                (check_x as f32, (row.y + row.h / 2) as f32),
                icon_sz,
                c.accent,
            );
        }
        let label_left = row.x + s.pad + icon_sz + s.gap;
        let label = Rect { x: label_left, w: (row.x + row.w).saturating_sub(label_left + s.pad), ..row };
        let suffix = if item.detected { "Detected" } else { "" };
        let suffix_width = if suffix.is_empty() { 0 } else { font.width(suffix) + s.pad };
        desktop::label(
            pixels,
            stride,
            font,
            Rect { w: label.w.saturating_sub(suffix_width), ..label },
            item.label,
            c.fg,
        );
        if item.detected {
            desktop::label_right(pixels, stride, font, label, suffix, c.muted);
        }
    }
    if scrolling {
        let track = Rect {
            x: area.x + s.hairline + rows_w,
            y: list_top + s.hairline,
            w: s.thumb + s.gap,
            h: visible * s.list_row,
        };
        desktop::scroll_thumb(pixels, stride, track, state.first, visible, state.rows.len(), &c, &s);
    }
    let footer = Rect { x: area.x + s.pad, y: area.y + area.h - s.footer, w: area.w - 2 * s.pad, h: s.footer };
    desktop::hline(pixels, stride, area.x, footer.y, area.w, &c, &s);
    desktop::label(pixels, stride, font.small(), footer, "Type to filter · Enter apply · Esc close", c.muted);
    state.painted = Some((Surface::new(size, m), state.generation));
    Some(area)
}

impl App {
    pub(super) fn language_highlights_ready(&mut self) -> Damage {
        if let Some(damage) = self.wrap_highlights_ready() {
            return damage;
        }
        if self.view.hex_active() {
            return Damage::default();
        }
        let rows = self.highlighting.as_mut().map_or_else(Vec::new, |host| host.worker_ready(&self.view));
        Damage { rows, status: true, ..Default::default() }
    }

    pub(super) fn apply_language_mappings(
        &mut self,
        mappings: kwil_view_model::language_selection::AcceptedLanguageMappings,
    ) {
        self.close_language();
        let wrapped = self.wrap_owns_text() || self.view.wrap_input_blocked();
        if let Some(host) = &mut self.highlighting {
            host.apply_mappings(mappings);
            if !wrapped && !self.view.hex_active() {
                host.update(&self.view);
            }
        }
        if wrapped {
            self.wrap_update_highlights();
        }
        self.apply(Damage { status: true, ..Default::default() });
    }

    pub(super) fn language_open(&self) -> bool {
        self.language_picker.is_open()
    }

    pub(super) fn language_owns_input(&self) -> bool {
        self.language_open() || self.language_picker.area.is_some()
    }

    pub(super) fn close_language(&mut self) {
        if !self.language_open() {
            return;
        }
        self.language_picker.close();
        self.ime_destination = Some(ime::Destination::Cancelled);
        self.search_ime = None;
        self.logs_ime = None;
        self.composing = false;
        if let Some(keys) = &mut self.keys {
            keys.cancel_pending();
            keys.set_context(kwil_core_commands::Context::Editor);
        }
        self.request_frame();
    }

    pub(super) fn sync_language_identity(&mut self) {
        if self.language_picker.ticket.as_ref().is_some_and(|ticket| !ticket.is_current(&self.view)) {
            self.close_language();
        }
    }

    pub(super) fn dispatch_language(&mut self, command: &str) -> bool {
        if command != "file.setType" {
            return false;
        }
        if self.file_modal() || self.save_path.is_some() || self.welcome.visible() {
            return true;
        }
        let Some(host) = &self.highlighting else {
            let damage = self.view.set_notice("Highlighting is starting; try the language picker again shortly".into());
            self.apply(damage);
            return true;
        };
        let ticket = host.language_picker(&self.view);
        self.close_context();
        self.close_search();
        self.close_logs();
        self.menu_set(menu::State::Closed, false);
        self.goto = None;
        self.goto_epoch = self.goto_epoch.checked_add(1).expect("goto input epoch exhausted");
        if let Some(palette) = &mut self.palette {
            let _ = palette.input(kwil_view_model::palette_session::PaletteInput::Cancel);
        }
        if let Some(panel) = &mut self.settings_panel {
            panel.close();
        }
        self.settings_view = Default::default();
        self.settings_epoch = self.settings_epoch.checked_add(1).expect("settings input epoch exhausted");
        self.palette_dirty = true;
        self.ime_destination = Some(ime::Destination::Cancelled);
        self.search_ime = None;
        self.logs_ime = None;
        self.cancel_logs_composition();
        self.composing = false;
        self.drag = None;
        self.selecting = false;
        self.wheel.clear();
        if let Some(keys) = &mut self.keys {
            keys.cancel_pending();
            keys.set_context(kwil_core_commands::Context::Palette);
        }
        self.language_picker.open(ticket);
        self.update_pointer_cursor();
        self.request_frame();
        true
    }

    fn accept_language(&mut self, index: usize) {
        let wrapped = self.wrap_owns_text() || self.view.wrap_input_blocked();
        let ticket = self.language_picker.ticket.clone();
        let row = self.language_picker.rows.get(index).copied();
        if let (Some(ticket), Some(row), Some(host)) = (ticket, row, &mut self.highlighting)
            && ticket.is_current(&self.view)
        {
            // Same choice still needs fresh status and an update after closing;
            // a changed choice reissues highlighting without a document edit.
            host.apply_picker(&self.view, &ticket, row.choice);
            if !wrapped {
                host.update(&self.view);
            }
        }
        if wrapped {
            self.wrap_update_highlights();
        }
        self.close_language();
        self.apply(Damage { status: true, ..Default::default() });
    }

    pub(super) fn language_key(&mut self, event: &HostKey<'_>) -> bool {
        if !self.language_owns_input() {
            return false;
        }
        self.sync_language_identity();
        if !self.language_open() {
            return true;
        }
        let ctrl = self.mods.control_key() || self.mods.super_key();
        let action = match event.logical_key {
            Key::Named(NamedKey::ArrowUp) => Some(Move::Previous),
            Key::Named(NamedKey::ArrowDown) => Some(Move::Next),
            Key::Named(NamedKey::Home) => Some(Move::Home),
            Key::Named(NamedKey::End) => Some(Move::End),
            Key::Named(NamedKey::Backspace) => {
                if self.language_picker.backspace() {
                    self.request_frame();
                }
                None
            }
            Key::Named(NamedKey::Delete) => {
                if self.language_picker.delete() {
                    self.request_frame();
                }
                None
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if self.language_picker.move_cursor(true) {
                    self.request_frame();
                }
                None
            }
            Key::Named(NamedKey::ArrowRight) => {
                if self.language_picker.move_cursor(false) {
                    self.request_frame();
                }
                None
            }
            Key::Named(NamedKey::Enter) if !event.repeat => {
                if !self.language_picker.rows.is_empty() {
                    self.accept_language(self.language_picker.selected);
                }
                None
            }
            Key::Named(NamedKey::Escape) if !event.repeat => {
                self.close_language();
                None
            }
            _ if !ctrl || self.mods.alt_key() => {
                if let Some(text) = event.text
                    && self.language_picker.edit_query(text)
                {
                    self.request_frame();
                }
                None
            }
            _ => None,
        };
        if let Some(action) = action
            && self.language_picker.navigate(action)
        {
            self.request_frame();
        }
        // All keys belong to the list, including editor bindings and text.
        true
    }

    pub(super) fn language_mouse(&mut self) {
        if !self.language_open() {
            return;
        }
        let surface = Surface::new(self.pending_resize.unwrap_or(self.size), &self.ui);
        if let Some(index) = self.language_picker.hit(self.pointer, surface, &self.view) {
            self.accept_language(index);
        } else if self.language_picker.area.is_none_or(|area| !area.contains(self.pointer)) {
            self.close_language();
        }
    }

    pub(super) fn language_track(&mut self) {
        if !self.language_open() {
            return;
        }
        let surface = Surface::new(self.pending_resize.unwrap_or(self.size), &self.ui);
        let hover = self.language_picker.hit(self.pointer, surface, &self.view);
        if self.language_picker.hover != hover {
            self.language_picker.hover = hover;
            self.language_picker.dirty = true;
            self.request_frame();
        }
    }

    pub(super) fn language_wheel(&mut self, delta: MouseScrollDelta) {
        let changed = match delta {
            MouseScrollDelta::LineDelta(_, y) => {
                if y == 0.0 {
                    return;
                }
                self.language_picker.scroll(y > 0.0)
            }
            MouseScrollDelta::PixelDelta(point) => {
                let threshold = desktop::Sizes::new(&self.ui).list_row.max(1) as f64;
                self.language_picker.wheel_accum += point.y;
                let steps = (self.language_picker.wheel_accum / threshold).trunc() as isize;
                if steps == 0 {
                    return;
                }
                self.language_picker.wheel_accum -= steps as f64 * threshold;
                self.language_picker.scroll_rows(-steps.clamp(-8, 8))
            }
        };
        if changed {
            self.request_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shutdown_highlights(host: kwil_view_model::highlight_session::HighlightSession) {
        if let std::ops::ControlFlow::Break(error) = host.shutdown() {
            panic!("highlight shutdown refused: {error:?}");
        }
    }
    use kwil_view_model::highlight_session::HighlightSession;
    use std::time::{Duration, Instant};

    fn bytes(app: &App) -> Vec<u8> {
        let snapshot = app.view.editor().unwrap().document().snapshot();
        snapshot.chunks(0..snapshot.len()).unwrap().flat_map(|chunk| chunk.unwrap().to_vec()).collect()
    }

    fn press(app: &mut App, key: NamedKey) {
        app.key_after_settings(None, &HostKey { logical_key: Key::Named(key), text: None, repeat: false });
    }

    #[test]
    fn host_palette_menu_keymap_paths_own_input_and_apply_without_editing() {
        use kwil_view_model::highlighting::{Language, LanguageChoice};
        let (mut app, _) = crate::search_ui::host_dispatch_tests::host("unchanged source");
        app.highlighting = Some(HighlightSession::new(|| {}).unwrap());
        let revision = app.view.editor().unwrap().document().revision();
        let original = bytes(&app);
        let document = app.view.active_id();
        app.dispatch_palette("navigation.goToLine");
        assert!(app.goto.is_some());
        app.palette_action(kwil_core_commands::palette::PaletteAction::Command("file.setType"));
        assert!(app.language_open());
        assert!(app.goto.is_none());
        app.ime_preedit("composition");
        assert!(!app.composing);
        assert!(matches!(app.ime_capture(), ime::Destination::Cancelled));
        app.key_after_settings(
            None,
            &HostKey { logical_key: Key::Character("x".into()), text: Some("x"), repeat: false },
        );
        app.edit(input::Action::Text("cannot edit behind list".into()));
        assert_eq!(bytes(&app), original);
        assert_eq!(app.language_picker.query, "x", "typing filters the language list");
        press(&mut app, NamedKey::Backspace);
        assert_eq!(app.language_picker.query, "");
        let row = app
            .language_picker
            .rows
            .iter()
            .position(|row| row.choice == LanguageChoice::Explicit(Language::Python))
            .unwrap();
        app.language_picker.selected = row;
        app.pending = Damage::default();
        press(&mut app, NamedKey::Enter);
        assert!(!app.language_open());
        assert_eq!(
            app.highlighting.as_ref().unwrap().language_choice(document),
            LanguageChoice::Explicit(Language::Python)
        );
        assert!(app.pending.status, "choice updates status without a document edit");
        assert_eq!(app.view.editor().unwrap().document().revision(), revision);
        assert_eq!(bytes(&app), original);
        assert!(
            chrome::language_segment(app.highlighting.as_ref().unwrap().language_status(&app.view)).command
                == Some("file.setType")
        );
        app.run_menu_command(None, "file.setType");
        assert!(app.language_open());
        press(&mut app, NamedKey::Escape);
        app.settings.bindings.push(kwil_core_commands::Binding {
            keys: "ctrl+l".into(),
            command: "file.setType".into(),
            context: Some(kwil_core_commands::Context::Editor),
            mode: None,
        });
        app.keys = None;
        app.mods = ModifiersState::CONTROL;
        app.key_after_settings(None, &HostKey { logical_key: Key::Character("l".into()), text: None, repeat: false });
        assert!(app.language_open(), "configured keymap reaches the same picker");
        shutdown_highlights(app.highlighting.take().unwrap());
    }

    #[test]
    fn typed_quotes_follow_the_language_chosen_for_an_untitled_tab() {
        use kwil_view_model::highlighting::{Language, LanguageChoice};
        let (mut app, _receiver) = crate::search_ui::host_dispatch_tests::host("");
        app.highlighting = Some(HighlightSession::new(|| {}).unwrap());
        app.edit(input::Action::Text("'".into()));
        assert_eq!(bytes(&app), b"'", "plain text keeps the apostrophe");
        app.edit(input::Action::Command("edit.backspace"));
        let id = app.view.active_id();
        let choice = LanguageChoice::Explicit(Language::from_id("javascript").unwrap());
        assert!(app.highlighting.as_mut().unwrap().set_language_choice(&app.view, id, choice));
        app.edit(input::Action::Text("'".into()));
        assert_eq!(bytes(&app), b"''");
        shutdown_highlights(app.highlighting.take().unwrap());
    }

    #[test]
    fn host_rejects_stale_tab_click_and_keeps_overlay_input_until_restore() {
        use kwil_view_model::highlighting::LanguageChoice;
        let (mut app, _) = crate::search_ui::host_dispatch_tests::host("original tab");
        app.highlighting = Some(HighlightSession::new(|| {}).unwrap());
        app.dispatch_language("file.setType");
        let surface = app.overlay_surface();
        let area = Rect { x: 100, y: 100, w: 250, h: 36 };
        app.language_picker.area = Some(area);
        app.language_picker.hits.push(area, 1);
        app.language_picker.painted = Some((surface, app.language_picker.generation));
        app.pointer = (120, 110);
        app.view.file_command("file.new").unwrap();
        let new_document = app.view.active_id();
        app.language_mouse();
        assert_eq!(app.highlighting.as_ref().unwrap().language_choice(new_document), LanguageChoice::Automatic);
        app.apply(Damage { status: true, ..Default::default() });
        assert!(!app.language_open(), "host closes the invalid ticket");
        assert!(app.language_owns_input(), "old painted pixels cannot click through before restore");
        press(&mut app, NamedKey::Enter);
        assert_eq!(app.view.active_id(), new_document);
        app.language_picker.area.take();
        assert!(!app.language_owns_input());
        shutdown_highlights(app.highlighting.take().unwrap());
    }

    #[test]
    fn host_mapping_reload_and_syntax_ready_refresh_unchanged_revision_status() {
        use kwil_view_model::{highlighting::Language, language_selection::AcceptedLanguageMappings};
        let (mut app, _) = crate::search_ui::host_dispatch_tests::host("const value = 1;");
        let directory = std::env::temp_dir().join(format!(
            "kwil-language-host-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("source.custom");
        std::fs::write(&path, b"const value = 1;").unwrap();
        let file = kwil_core_text::TextFile::open(&path).unwrap();
        file.build_index(1).unwrap();
        app.view = Workspace::new(View::new(Some((path.clone(), file)))).unwrap();
        app.view.set_rows(3);
        let revision = app.view.editor().unwrap().document().revision();
        let (sender, receiver) = std::sync::mpsc::channel();
        app.highlighting = Some(
            HighlightSession::new(move || {
                let _ = sender.send(());
            })
            .unwrap(),
        );
        for language in [Language::Python, Language::Rust] {
            let accepted = AcceptedLanguageMappings::prepare(&std::collections::BTreeMap::from([(
                "custom".into(),
                language.id().into(),
            )]))
            .unwrap();
            app.pending = Damage::default();
            app.apply_language_mappings(accepted);
            assert!(app.pending.status);
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.highlighting.as_ref().unwrap().detected_language(&app.view) != Some(language) {
                receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                let damage = app.language_highlights_ready();
                assert!(damage.status, "syntax-only detection changes still damage status");
                app.apply(damage);
            }
            assert_eq!(app.highlighting.as_ref().unwrap().language_status(&app.view).label(), language.id());
            assert_eq!(app.view.editor().unwrap().document().revision(), revision);
        }
        shutdown_highlights(app.highlighting.take().unwrap());
        drop(app);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn painted_language_actions_reject_tab_epoch_surface_and_unpainted_navigation() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        let host = HighlightSession::new(|| {}).unwrap();
        let mut picker = LanguagePickerUi::default();
        picker.open(host.language_picker(&workspace));
        let m = chrome::Metrics::new(1.0);
        let surface = Surface::new((800, 600), &m);
        let area = Rect { x: 200, y: 200, w: 250, h: 36 };
        let point = (220, 210);
        let paint = |picker: &mut LanguagePickerUi| {
            picker.hits = Hits::default();
            picker.hits.push(area, 0);
            picker.painted = Some((surface, picker.generation));
        };
        assert_eq!(picker.hit(point, surface, &workspace), None, "no action before paint");
        paint(&mut picker);
        assert_eq!(picker.hit(point, surface, &workspace), Some(0));
        assert_eq!(picker.hit(point, Surface::new((801, 600), &m), &workspace), None, "resize before paint");
        assert_eq!(
            picker.hit(point, Surface::new((800, 600), &chrome::Metrics::new(1.5)), &workspace),
            None,
            "DPI before paint"
        );
        picker.navigate(Move::Next);
        assert_eq!(picker.hit(point, surface, &workspace), None, "selection may move the visible window");
        paint(&mut picker);
        let original = workspace.active_id();
        workspace.file_command("file.new").unwrap();
        assert_eq!(picker.hit(point, surface, &workspace), None, "same revision in another tab");
        assert!(workspace.activate(original));
        assert_eq!(picker.hit(point, surface, &workspace), None, "returning to a tab cannot revive its ticket");
        shutdown_highlights(host);
    }

    #[test]
    fn keyboard_navigation_reaches_catalogue_edges_and_close_revokes_painted_actions() {
        let workspace = Workspace::new(View::new(None)).unwrap();
        let host = HighlightSession::new(|| {}).unwrap();
        let mut picker = LanguagePickerUi::default();
        picker.open(host.language_picker(&workspace));
        assert_eq!(picker.rows.len(), picker.ticket.as_ref().unwrap().items("").count());
        picker.navigate(Move::End);
        assert_eq!(picker.selected, picker.rows.len() - 1);
        assert!(!picker.navigate(Move::Next));
        picker.navigate(Move::Previous);
        assert_eq!(picker.selected, picker.rows.len() - 2);
        picker.navigate(Move::Home);
        assert_eq!(picker.selected, 0);
        assert!(!picker.navigate(Move::Previous));
        let surface = Surface::new((800, 600), &chrome::Metrics::new(1.0));
        picker.hits.push(Rect { x: 20, y: 20, w: 100, h: 40 }, 0);
        picker.painted = Some((surface, picker.generation));
        picker.close();
        assert!(!picker.is_open());
        assert_eq!(picker.hit((30, 30), surface, &workspace), None);
        shutdown_highlights(host);
    }

    #[test]
    fn status_card_fits_surface_and_reveals_every_catalogue_row_at_monitor_scales() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let m = chrome::Metrics::new(scale);
            for size in [(800usize, 600usize), (1280, 720), (3840, 2160), (160, 90)] {
                let anchor = Rect {
                    x: size.0.saturating_sub(m.dip(100.0)),
                    y: size.1.saturating_sub(m.status),
                    w: m.dip(100.0),
                    h: m.status,
                };
                let Some((area, visible)) = card(size, anchor, &m, 33) else { continue };
                assert!(area.x + area.w <= size.0);
                assert!(area.y + area.h < anchor.y);
                assert!(area.w as f64 / scale >= 180.0);
                assert!(visible > 0 && visible <= 10);
                for selected in 0..33 {
                    let first = desktop::reveal(0, selected, visible, 33);
                    assert!(selected >= first && selected < first + visible);
                }
            }
        }
    }

    #[test]
    fn language_picker_filters_by_query_and_wheel_scrolls_without_moving_selection() {
        let workspace = Workspace::new(View::new(None)).unwrap();
        let host = HighlightSession::new(|| {}).unwrap();
        let mut picker = LanguagePickerUi::default();
        picker.open(host.language_picker(&workspace));
        let total = picker.rows.len();
        picker.visible = 5;
        picker.selected = 0;
        assert!(picker.scroll(false));
        assert_eq!(picker.selected, 0, "wheel must not move selection");
        assert!(picker.first > 0, "wheel scrolls viewport");
        assert!(picker.edit_query("rust"));
        assert!(picker.rows.len() < total && !picker.rows.is_empty());
        assert!(picker.backspace());
        assert_eq!(picker.query, "rus");
        shutdown_highlights(host);
    }

    #[test]
    fn language_wheel_pixel_delta_scales_by_row_height_and_emits_multiple_rows() {
        let (mut app, _) = crate::search_ui::host_dispatch_tests::host("fn main() {}");
        let host = HighlightSession::new(|| {}).unwrap();
        app.ui = chrome::Metrics::new(1.5);
        app.language_picker.open(host.language_picker(&app.view));
        app.language_picker.visible = 5;
        app.language_picker.first = 0;
        let row_h = desktop::Sizes::new(&app.ui).list_row.max(1) as f64;
        // Swipe down by 3.5 row heights -> scrolls 3 rows, retains 0.5 row remainder.
        app.language_wheel(MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(0.0, -3.5 * row_h)));
        assert_eq!(app.language_picker.first, 3);
        assert!((app.language_picker.wheel_accum + 0.5 * row_h).abs() < 1e-6);
        shutdown_highlights(host);
    }
}
