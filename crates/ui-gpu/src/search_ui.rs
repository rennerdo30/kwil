//! Search card input and drawing. The frontend host owns event-loop dispatch,
//! clipboard access, IME capture and coherent SearchAction admission.
use super::*;
use crate::canvas::Canvas;
use kwil_core_commands::theme::{Theme, UiRole};
use kwil_view_model::search_panel::SearchField;
use kwil_view_model::search_panel::{SearchInput, SearchMode, SearchOutcome, SearchPanel};
use kwil_view_model::search_results::ResultRow;

const LINE_IS_GONE: &str = "This line has changed since the search";

pub(super) fn blocks_copy(open: bool, displayed: bool) -> bool {
    open || displayed
}
#[cfg(test)]
pub(super) fn area(size: (usize, usize), cw: usize, ch: usize, mode: SearchMode) -> Option<Rect> {
    let (cw, ch) = (cw.max(1), ch.max(1));
    let columns = (size.0 / cw).min(100);
    let rows = (size.1 / ch).min(if mode == SearchMode::Files { 22 } else { 9 });
    if columns < 16 || rows < 5 {
        return None;
    }
    let (w, h) = (columns * cw, rows * ch);
    Some(Rect { x: (size.0 - w) / 2, y: 0, w, h })
}
#[cfg(all(test, windows))]
fn label(field: SearchField) -> &'static str {
    match field {
        SearchField::Query => "Find",
        SearchField::Replacement => "Replace",
        SearchField::Root => "Folder",
        SearchField::Include => "Include",
        SearchField::Exclude => "Exclude",
    }
}
#[cfg(all(test, windows))]
pub(super) fn draw(
    panel: &SearchPanel,
    pixels: &mut [u32],
    size: (usize, usize),
    font: &mut Font,
    theme: &Theme,
) -> Option<Rect> {
    if !panel.is_open() {
        return None;
    }
    let rect = area(size, font.cw, font.ch, panel.mode())?;
    let (cw, ch) = (font.cw, font.ch);
    let columns = rect.w / cw;
    let rows = rect.h / ch;
    let color = |role| theme_ui::rgb(theme, role);
    let (bg, fg, muted, accent, selection) = (
        color(UiRole::PanelBackground),
        color(UiRole::PanelForeground),
        color(UiRole::GutterForeground),
        color(UiRole::Accent),
        color(UiRole::Selection),
    );
    Canvas::new(pixels, size.0).fill(rect, bg);
    let title = match panel.mode() {
        SearchMode::Find => "Find",
        SearchMode::Replace => "Find and replace",
        SearchMode::Files => "Find in files",
    };
    draw_text(pixels, size.0, font, rect.x + cw, rect.y, title.as_bytes(), columns - 2, accent, bg);
    let fields = panel.visible_fields();
    let visible_fields = fields.len().min(rows.saturating_sub(4));
    let field_first = fields
        .iter()
        .position(|field| *field == panel.field())
        .unwrap_or(0)
        .saturating_sub(visible_fields.saturating_sub(1));
    for (index, &field) in fields.iter().skip(field_first).take(visible_fields).enumerate() {
        let y = rect.y + (index + 1) * ch;
        let active = panel.field() == field;
        let row_bg = if active { selection } else { bg };
        Canvas::new(pixels, size.0).fill(Rect { x: rect.x, y, w: rect.w, h: ch }, row_bg);
        draw_text(
            pixels,
            size.0,
            font,
            rect.x + cw,
            y,
            label(field).as_bytes(),
            9,
            if active { accent } else { muted },
            row_bg,
        );
        let width = columns.saturating_sub(12);
        let (text, cursor) = panel.text(field);
        let window = kwil_view_model::palette_session::text_window(text, cursor, width);
        draw_text(pixels, size.0, font, rect.x + 11 * cw, y, window.text.as_bytes(), width, fg, row_bg);
        if active {
            Canvas::new(pixels, size.0)
                .fill(Rect { x: rect.x + (11 + window.cursor) * cw, y: y + ch.saturating_sub(2), w: cw, h: 1 }, accent);
        }
    }
    let flags_row = visible_fields + 1;
    let options = panel.options();
    let flags = format!(
        "Alt+R Regex:{}  Alt+C Case:{}  Alt+W Word:{}  Alt+S Selection:{}",
        on(options.regex),
        on(options.case_sensitive),
        on(options.whole_word),
        on(options.in_selection)
    );
    draw_text(pixels, size.0, font, rect.x + cw, rect.y + flags_row * ch, flags.as_bytes(), columns - 2, muted, bg);
    let first_row = flags_row + 1;
    let visible = rows.saturating_sub(first_row + 2);
    let first = panel.selected().saturating_sub(visible.saturating_sub(1));
    for (index, row) in panel.results().iter().enumerate().skip(first).take(visible) {
        let y = rect.y + (first_row + index - first) * ch;
        let row_bg = if index == panel.selected() { selection } else { bg };
        Canvas::new(pixels, size.0).fill(Rect { x: rect.x, y, w: rect.w, h: ch }, row_bg);
        draw_text(
            pixels,
            size.0,
            font,
            rect.x + cw,
            y,
            row.label.as_bytes(),
            columns - 2,
            if row.is_hit { fg } else { color(UiRole::Error) },
            row_bg,
        );
    }
    draw_text(
        pixels,
        size.0,
        font,
        rect.x + cw,
        rect.y + (rows - 2) * ch,
        panel.status().as_bytes(),
        columns - 2,
        accent,
        bg,
    );
    let help = if panel.mode() == SearchMode::Replace {
        "Enter Next  Shift+Enter Previous  Ctrl+Enter Replace  Ctrl+Shift+Enter All  Esc Close"
    } else if panel.mode() == SearchMode::Files {
        "Enter Toggle  Ctrl+Enter Preview  Ctrl+Shift+Enter Apply  PgUp/PgDn Results  Esc Close"
    } else {
        "Enter Next  Shift+Enter Previous  Ctrl+D Add cursor  Tab Field  Esc Close"
    };
    draw_text(pixels, size.0, font, rect.x + cw, rect.y + (rows - 1) * ch, help.as_bytes(), columns - 2, muted, bg);
    Some(rect)
}
#[cfg(all(test, windows))]
fn on(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}
fn input_for_key<'a>(
    panel: &SearchPanel,
    event: &'a HostKey<'a>,
    mods: ModifiersState,
) -> Result<Option<SearchInput<'a>>, String> {
    let ctrl = mods.control_key() || mods.super_key();
    let input = match &event.logical_key {
        Key::Named(NamedKey::Escape) => SearchInput::Cancel,
        Key::Named(NamedKey::Tab) => {
            if mods.shift_key() {
                SearchInput::PreviousField
            } else {
                SearchInput::NextField
            }
        }
        Key::Named(NamedKey::Enter) if mods.alt_key() && panel.folder_preview() => SearchInput::FolderDetails,
        Key::Named(NamedKey::Enter) if ctrl && matches!(panel.mode(), SearchMode::Replace | SearchMode::Files) => {
            if mods.shift_key() {
                SearchInput::ReplaceAll
            } else {
                SearchInput::ReplaceNext
            }
        }
        Key::Named(NamedKey::Enter) if panel.mode() == SearchMode::Files => accept(panel),
        Key::Named(NamedKey::Enter | NamedKey::F3) => {
            if mods.shift_key() {
                SearchInput::Previous
            } else {
                SearchInput::Next
            }
        }
        Key::Named(NamedKey::ArrowUp) if panel.mode() == SearchMode::Files => SearchInput::RowPrevious,
        Key::Named(NamedKey::ArrowDown) if panel.mode() == SearchMode::Files => SearchInput::RowNext,
        Key::Named(NamedKey::PageUp) if panel.mode() == SearchMode::Files => SearchInput::PagePrevious,
        Key::Named(NamedKey::PageDown) if panel.mode() == SearchMode::Files => SearchInput::PageNext,
        Key::Named(NamedKey::ArrowUp) => SearchInput::Previous,
        Key::Named(NamedKey::ArrowDown) => SearchInput::Next,
        Key::Named(NamedKey::Backspace) => SearchInput::Backspace,
        Key::Named(NamedKey::Delete) => SearchInput::Delete,
        Key::Named(NamedKey::ArrowLeft) => SearchInput::Left,
        Key::Named(NamedKey::ArrowRight) => SearchInput::Right,
        Key::Named(NamedKey::Home) => SearchInput::Home,
        Key::Named(NamedKey::End) => SearchInput::End,
        Key::Character(c) if mods.alt_key() && !ctrl => match c.to_lowercase().as_str() {
            "r" => SearchInput::ToggleRegex,
            "c" => SearchInput::ToggleCase,
            "w" => SearchInput::ToggleWord,
            "s" => SearchInput::ToggleSelection,
            _ => return Ok(None),
        },
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("d") => SearchInput::AddCursor,
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("a") => SearchInput::SelectAll,
        _ if !ctrl || (mods.control_key() && mods.alt_key()) => {
            return Ok(event.text.filter(|text| !text.chars().any(char::is_control)).map(SearchInput::Text));
        }
        _ => return Ok(None),
    };
    Ok(Some(input))
}
/// Enter in the folder panel: include or exclude a preview row, else open the
/// selected result and continue in the text.
fn accept(panel: &SearchPanel) -> SearchInput<'static> {
    if panel.folder_preview() { SearchInput::SelectRow(panel.selected()) } else { SearchInput::OpenResult }
}
/// Search hits over the strip the body has already painted.
pub(super) fn draw_signal(panel: &SearchPanel, pixels: &mut [u32], stride: usize, area: Rect, theme: &Theme) {
    if area.h == 0 {
        return;
    }
    let color = theme_ui::rgb(theme, UiRole::SearchMatch);
    for (index, count) in panel.signal().iter().enumerate() {
        if *count != 0 {
            let y = area.y + index * area.h / panel.signal().len();
            Canvas::new(pixels, stride).fill(Rect { x: area.x, y, w: area.w, h: 1 }, color);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_search_pixels_block_copy_until_overlay_restored() {
        assert!(blocks_copy(false, true));
        assert!(blocks_copy(true, false));
        assert!(!blocks_copy(false, false));
    }
    #[test]
    fn search_card_is_bounded_at_actual_dpi_and_small_sizes() {
        for (size, cell) in [((800, 600), (8, 16)), ((3840, 2160), (24, 48)), ((128, 80), (8, 16))] {
            let a = area(size, cell.0, cell.1, SearchMode::Files).unwrap();
            assert!(a.x + a.w <= size.0 && a.y + a.h <= size.1);
        }
        assert!(area((50, 50), 8, 16, SearchMode::Find).is_none());
    }
    #[test]
    #[cfg(windows)]
    fn cpu_search_card_and_signal_use_current_theme_instead_of_dark_constants() {
        let mut panel = SearchPanel::default();
        panel.open(SearchMode::Find, &Default::default()).unwrap();
        let mut font = Font::load(14.0).expect("Windows monospace font");
        let size = (80 * font.cw, 10 * font.ch);
        let mut pixels = vec![0; size.0 * size.1];
        let theme = Theme::builtin(kwil_core_commands::theme::Scheme::Light);
        let rect = draw(&panel, &mut pixels, size, &mut font, &theme).unwrap();
        assert_eq!(pixels[rect.y * size.0 + rect.x], theme_ui::rgb(&theme, UiRole::PanelBackground));
        let strip = Rect { x: 0, y: 0, w: 2, h: size.1 };
        pixels[0] = 0x123456;
        draw_signal(&panel, &mut pixels, size.0, strip, &theme);
        assert_eq!(pixels[0], 0x123456, "without hits the strip keeps the row's own colour");
    }
}

/// Metadata fence retained across an asynchronous navigation. No source bytes.
pub(super) struct Origin {
    document: kwil_view_model::SessionDocumentId,
    epoch: u64,
    editor: Option<(u64, u64, Vec<kwil_view_model::Cursor>, usize)>,
}
impl Origin {
    fn capture(view: &Workspace) -> Option<Self> {
        Some(Self {
            document: view.active_id(),
            epoch: view.input_epoch(),
            editor: view.editor().map(|editor| {
                (
                    editor.document().revision(),
                    editor.next_edit_sequence(),
                    editor.cursors().to_vec(),
                    editor.primary_index(),
                )
            }),
        })
    }
    fn matches(&self, view: &Workspace) -> bool {
        self.document == view.active_id()
            && self.epoch == view.input_epoch()
            && match (&self.editor, view.editor()) {
                (Some((revision, sequence, cursors, primary)), Some(editor)) => {
                    editor.document().revision() == *revision
                        && editor.next_edit_sequence() == *sequence
                        && editor.cursors() == cursors
                        && editor.primary_index() == *primary
                }
                (None, None) => true,
                _ => false,
            }
    }
}
pub(super) struct Composition {
    destination: kwil_view_model::search_panel::SearchDestination,
    origin: Origin,
}

impl App {
    /// Window regions: the folder list comes off the left of the body, then the
    /// docked search panel off its bottom.
    fn regions(&self) -> (chrome::Layout, Option<Rect>, Option<Rect>) {
        let mut layout = chrome::layout(self.size, &self.ui, self.settings.tabs.layout);
        let folder = self.folder_split(&mut layout);
        let height = self.search_view.dock.height;
        let dock = search_dock::area(&self.search_panel, layout.body, &self.ui, self.ch(), height);
        if let Some(dock) = dock {
            layout.body.height -= dock.h;
        }
        (layout, folder, dock)
    }
    pub(super) fn layout(&self) -> chrome::Layout {
        self.regions().0
    }
    pub(super) fn folder_area(&self) -> Option<Rect> {
        self.regions().1
    }
    pub(super) fn search_dock_area(&self) -> Option<Rect> {
        self.regions().2
    }
    /// The control under the pointer, unless something lies over it.
    pub(super) fn search_hover(&mut self) {
        let hover = (self.surface_at(self.pointer) == Layer::Search)
            .then(|| search_view::hover(&self.search_view, self.pointer))
            .flatten();
        if hover != self.search_view.hover {
            self.search_view.hover = hover;
            self.search_dirty = true;
            self.request_frame();
        }
    }
    /// A left press that the search surface takes, or that takes the keyboard
    /// away from it.
    pub(super) fn search_pressed(&mut self) -> bool {
        match self.surface_at(self.pointer) {
            Layer::Search => return self.search_mouse(),
            // A menu opens above the panel and returns the keyboard to it.
            Layer::Page | Layer::Logs if !self.layout().menu.contains(self.pointer.0, self.pointer.1) => {
                self.search_unfocus();
            }
            _ => {}
        }
        false
    }
    /// The left button over the search surface or the log view. The search goes
    /// first and gives the keyboard away, so that the log view takes this very
    /// press. True when one of them took it.
    pub(super) fn panels_button(&mut self, pressed: bool) -> bool {
        if pressed && self.search_pressed() {
            return true;
        }
        if !self.logs.owns_body() || self.logs_blocked() {
            return false;
        }
        if pressed {
            self.pointer_down();
            self.drag.is_some() || self.logs_mouse()
        } else {
            self.drag.take().is_some() || self.logs.owns_point(self.pointer)
        }
    }
    /// `search_covered` for a frame: a control that cannot be pressed under what
    /// lies over it is not highlighted either.
    pub(super) fn search_cover(&mut self) -> bool {
        let covered = self.search_covered();
        if covered && self.search_view.hover.take().is_some() {
            self.search_dirty = true;
        }
        covered
    }
    /// Whether news of the panel may be painted now. Results stream in and files
    /// are replaced much faster than anyone reads about it; what is held back is
    /// painted when it is due.
    pub(super) fn search_paint_admitted(&mut self) -> bool {
        let running = self.search_panel.is_replacing() || self.search.as_ref().is_some_and(|s| s.is_searching());
        let streaming = running && self.search_panel.mode() == SearchMode::Files;
        self.search_view.dock.pace.admit(streaming, std::time::Instant::now())
    }
    /// A held-back repaint of the streaming result list is due.
    pub(super) fn search_pace_due(&mut self, now: std::time::Instant) {
        if self.search_view.dock.pace.take_due(now) {
            self.search_dirty = true;
            self.request_frame();
        }
    }
    /// The interface font arrived for a new monitor scale, or the face for
    /// characters that were drawn as boxes: everything that uses it repaints.
    pub(super) fn chrome_font_changed(&mut self) {
        self.chrome_dirty = true;
        self.menu_dirty = true;
        self.folder.dirty |= self.folder_shown();
        self.search_dirty |= self.search_panel.is_open();
    }
    /// The Find card lies over the text; the docked panel never does.
    pub(super) fn search_covers_text(&self) -> bool {
        self.search_panel.is_open() && self.search_panel.mode() != SearchMode::Files
    }
    /// The search panel has the keyboard.
    pub(super) fn search_focused(&self) -> bool {
        self.search_panel.is_open() && !self.search_unfocused
    }
    /// Where the open search surface belongs now, painted or not.
    fn search_rect(&self) -> Option<Rect> {
        if self.search_covers_text() {
            search_view::area(&self.search_panel, &self.ui, self.body_area())
        } else {
            self.search_dock_area()
        }
    }
    /// Give the keyboard to the text; the search surface stays open.
    pub(super) fn search_unfocus(&mut self) {
        if !self.search_focused() {
            return;
        }
        self.search_unfocused = true;
        self.search_dirty = true;
        self.search_ime = None;
        if let Some(keys) = &mut self.keys {
            keys.cancel_pending();
            keys.set_context(kwil_core_commands::Context::Editor);
        }
        self.request_frame();
    }
    /// Escape in the text closes the Find card, which covers text, before it
    /// changes the cursors. The docked search stays.
    pub(super) fn search_escape(&mut self) -> bool {
        let card = self.search_covers_text() && !self.view.hex_active();
        if card {
            self.search_input(SearchInput::Cancel);
        }
        card
    }
    /// Follow the pointer while the top edge of the docked panel is dragged.
    pub(super) fn search_dock_drag(&mut self) -> bool {
        let Some(grip) = self.search_view.dock.drag else { return false };
        let body = chrome::layout(self.size, &self.ui, self.settings.tabs.layout).body;
        let height = (body.y + body.height + grip).saturating_sub(self.pointer.1);
        self.search_view.dock.height = Some(height as f64 / self.ui.scale);
        // Keep the height the window really gives it, not where the pointer went.
        if let Some(area) = self.search_dock_area() {
            self.search_view.dock.height = Some(area.h as f64 / self.ui.scale);
        }
        self.search_dirty = true;
        self.request_frame();
        true
    }
    pub(super) fn search_dock_release(&mut self) -> bool {
        if self.search_view.dock.drag.take().is_none() {
            return false;
        }
        self.search_dirty = true;
        self.remember_placement();
        self.request_frame();
        true
    }
    /// ROOT supplies a native absolute workspace root resolved on its existing
    /// worker. SearchPanel preserves this PathBuf until an explicit field edit.
    pub(super) fn set_search_root(&mut self, root: std::path::PathBuf) {
        let result = match &mut self.search {
            Some(session) => self.search_panel.root_ready(session, &self.view, root),
            None => self.search_panel.set_root(root).map(|_| SearchOutcome::default()),
        };
        match result {
            Ok(outcome) => self.search_outcome(outcome),
            Err(error) => {
                self.search_notice(error);
                return;
            }
        }
        if self.search_panel.is_open() && self.search_panel.mode() == SearchMode::Files {
            self.search_dirty = true;
            self.request_frame();
        }
    }
    pub(super) fn start_search(&mut self) {
        if self.search.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        match kwil_view_model::search_session::SearchSession::new(move || {
            let _ = proxy.send_event(UserEvent::SearchReady);
        }) {
            Ok(mut session) => {
                session.group_results();
                self.search = Some(session);
                let outcome = self.search_panel.sync_document(self.search.as_mut().unwrap(), &self.view);
                self.search_origin = Origin::capture(&self.view);
                match outcome {
                    Ok(outcome) => self.search_outcome(outcome),
                    Err(error) => self.search_notice(error),
                }
            }
            Err(error) => self.search_notice(format!("Find unavailable: {error}; input is retained")),
        }
    }
    pub(super) fn search_notice(&mut self, error: String) {
        self.search_panel.set_error(error.clone());
        self.search_dirty = true;
        let damage = self.view.set_notice(error);
        self.apply(damage);
    }
    /// Make room for another surface: the card closes, and the docked panel,
    /// which covers nothing, only gives up the keyboard.
    pub(super) fn close_search(&mut self) {
        if self.search_panel.mode() == SearchMode::Files {
            self.search_unfocus();
            return;
        }
        if let Some(session) = &mut self.search {
            if !self.search_panel.is_open() {
                return;
            }
            let outcome = self.search_panel.close(session, &self.view);
            self.search_outcome(outcome);
        } else if self.search_panel.is_open()
            && let Ok(outcome) = self.search_panel.deferred_input(SearchInput::Cancel)
        {
            self.search_outcome(outcome);
        }
        self.search_ime = None;
        self.search_unfocused = false;
    }
    pub(super) fn search_settings_ready(&mut self) {
        let result = match &mut self.search {
            Some(session) => self.search_panel.settings_ready(session, &self.view, &self.settings.search),
            None => self.search_panel.sync_settings(&self.settings.search).map(|_| SearchOutcome::default()),
        };
        match result {
            Ok(outcome) => self.search_outcome(outcome),
            Err(error) => self.search_notice(error),
        }
    }
    pub(super) fn dispatch_search(&mut self, command: &str) -> bool {
        if !command.starts_with("search.") && command != "edit.selectNextMatch" {
            return false;
        }
        if self.view.file_prompt().is_some() || self.settings_open() {
            self.search_notice("Finish or cancel the current modal prompt before Find".into());
            return true;
        }
        if command == "search.substitute" {
            self.search_notice("Vim substitution arguments are not attached; use Replace".into());
            return true;
        }
        // Going through folder results leaves the keyboard where it is.
        let docked = self.search_panel.is_open() && self.search_panel.mode() == SearchMode::Files;
        match command {
            "search.nextResult" | "search.findNext" if docked => {
                self.search_input(SearchInput::NextResult);
                return true;
            }
            "search.previousResult" | "search.findPrevious" if docked => {
                self.search_input(SearchInput::PreviousResult);
                return true;
            }
            "search.nextResult" | "search.previousResult" => {
                let damage = self.view.set_notice("No search results to go to; use Find in Files first".into());
                self.apply(damage);
                return true;
            }
            _ => {}
        }
        if self.goto.take().is_some() {
            self.goto_epoch += 1;
            self.palette_redraw();
        }
        if let Some(palette) = &mut self.palette {
            let _ = palette.input(kwil_view_model::palette_session::PaletteInput::Cancel);
        }
        self.menu_set(menu::State::Closed, false);
        self.folder_focus(false);
        self.search_unfocused = false;
        self.search_origin = Origin::capture(&self.view);
        if self.search.is_none() {
            self.search_panel.set_replacing(command == "search.replaceInFiles");
            let mode = match command {
                "search.replace" => SearchMode::Replace,
                "search.findInFiles" | "search.replaceInFiles" | "search.setInclude" | "search.setExclude" => {
                    SearchMode::Files
                }
                _ => SearchMode::Find,
            };
            match self.search_panel.open(mode, &self.settings.search) {
                Ok(outcome) => {
                    if let Some(keys) = &mut self.keys {
                        self.search_panel.enter_context(keys);
                    }
                    self.search_outcome(outcome);
                    if command == "search.setInclude" {
                        self.search_input(SearchInput::Focus(SearchField::Include));
                    }
                    if command == "search.setExclude" {
                        self.search_input(SearchInput::Focus(SearchField::Exclude));
                    }
                    self.search_notice("Find is starting or unavailable; query input is retained".into());
                }
                Err(error) => self.search_notice(error),
            }
            return true;
        }
        let result =
            self.search_panel.command(self.search.as_mut().unwrap(), &self.view, command, &self.settings.search);
        match result {
            Ok(Some(outcome)) => {
                self.drag = None;
                self.selecting = false;
                self.composing = false;
                self.search_ime = None;
                self.ime_destination = Some(ime::Destination::Cancelled);
                if let Some(keys) = &mut self.keys {
                    self.search_panel.enter_context(keys);
                }
                self.search_outcome(outcome);
            }
            Ok(None) => self.search_notice(format!("Search command is not attached: {command}")),
            Err(error) => {
                if self.search_panel.is_open()
                    && let Some(keys) = &mut self.keys
                {
                    self.search_panel.enter_context(keys);
                }
                self.search_notice(error);
            }
        }
        true
    }
    pub(super) fn dispatch_search_call(&mut self, call: &kwil_core_commands::vim::Invocation) -> bool {
        if !self.dispatch_search(call.id) {
            return false;
        }
        // Vim /query is already parsed by the existing grammar. Preserve that
        // argument instead of silently opening an empty Find card.
        if call.id == "search.find"
            && let kwil_core_commands::vim::Argument::Search(query) = &call.argument
        {
            self.search_input(SearchInput::SelectAll);
            self.search_input(SearchInput::Text(query));
            self.search_input(SearchInput::Next);
        }
        true
    }
    pub(super) fn search_input(&mut self, input: SearchInput<'_>) {
        self.search_origin = Origin::capture(&self.view);
        let result = match &mut self.search {
            Some(session) => self.search_panel.input(session, &self.view, input),
            None => self.search_panel.deferred_input(input),
        };
        match result {
            Ok(outcome) => self.search_outcome(outcome),
            Err(error) => self.search_notice(error),
        }
    }
    pub(super) fn search_outcome(&mut self, mut outcome: SearchOutcome) {
        // An open panel shows its own state, so the status bar speaks for it
        // only where the window has no room for the panel. A closed one has
        // nothing to say; settings changes reach it too.
        let hidden = self.search_panel.is_open() && self.search_rect().is_none();
        if outcome.damage.status && (self.search_panel.is_open() || outcome.damage.restore_editor) {
            self.view.set_notice(if outcome.damage.restore_editor || !hidden {
                String::new()
            } else {
                self.search_panel.status().to_owned()
            });
        }
        if let Some(keys) = &mut self.keys {
            outcome.restore_context(keys);
        }
        self.search_dirty |= outcome.damage.panel || outcome.damage.signal;
        // The normal Damage merger clips and deduplicates these visible rows.
        let rows =
            if self.wrap_owns_text() { self.wrap_damage_source(0..u64::MAX).rows } else { outcome.damage.hit_rows };
        let damage = Damage { rows, status: outcome.damage.status, ..Default::default() };
        if let Some(action) = outcome.action.take() {
            self.search_action(action);
        }
        if outcome.focus_text {
            self.search_unfocus();
        }
        self.apply(damage);
    }
    pub(super) fn search_ready(&mut self) {
        let Some(session) = &mut self.search else {
            return;
        };
        // Bounded draining and retry-on-wake are owned by SearchSession/Panel.
        let mut outcome = self.search_panel.worker_ready(session, &self.view);
        if !self.search_paint_admitted() {
            if outcome.action.is_none() {
                return;
            }
            // The action cannot wait, only the painting can.
            outcome.damage = Default::default();
        }
        // Find Next and Replace Next also run with a closed panel, which shows
        // no error of its own.
        let failed = !self.search_panel.is_open()
            && outcome.damage.status
            && matches!(self.search_panel.message(), Some((_, true)));
        self.search_outcome(outcome);
        if failed {
            self.search_notice(self.search_panel.status().to_owned());
        }
    }
    fn search_action(&mut self, action: kwil_view_model::search_session::SearchAction) {
        use kwil_view_model::search_session::{SearchAction, SelectionMode};
        let folder_action = self.search_panel.folder_replacement_action(&action);
        self.wrap_sync_live();
        if !self.wrap_mutation_allowed() {
            if folder_action {
                self.search_panel
                    .folder_failed("Folder replacement stopped while wrapping settles; preview again".into());
            }
            return;
        }
        if matches!(action, SearchAction::FolderClosed { .. })
            && self
                .search
                .as_ref()
                .is_none_or(|session| !self.search_panel.validate_action(session, &self.view, &action))
        {
            self.search_panel.folder_failed("Folder action changed before admission".into());
            return;
        }
        if let SearchAction::FolderClosed { key, index, offset, plan, cancel } = action {
            if let Err(error) = self.view.submit_folder_closed(key.generation, index, offset, plan, cancel) {
                self.search_panel.folder_failed(error.to_string());
                self.search_notice(self.search_panel.status().to_owned());
            }
            return;
        }
        if self.search.as_ref().is_none_or(|session| !self.search_panel.validate_action(session, &self.view, &action))
            || (!self.search_panel.folder_replacement_action(&action)
                && self.search_origin.as_ref().is_none_or(|origin| !origin.matches(&self.view)))
        {
            if folder_action {
                self.search_panel.folder_failed("Folder replacement target changed; preview again".into());
                self.search_notice(self.search_panel.status().to_owned());
            } else {
                self.search_notice("Search navigation cancelled: its document, query or cursor changed".into());
            }
            return;
        }
        let acknowledgement = if matches!(&action, SearchAction::Replace(_)) {
            match self.search_panel.replacement_acknowledgement(self.search.as_ref().unwrap(), &self.view, &action) {
                Ok(acknowledgement) => Some(acknowledgement),
                Err(error) => {
                    self.search_notice(error);
                    return;
                }
            }
        } else {
            None
        };
        if let SearchAction::Replace(recipe) = action {
            let key = recipe.key;
            let Some(slot) = self.document.replacements.iter().position(Option::is_none) else {
                self.search_notice("Replacement acknowledgement capacity is occupied".into());
                return;
            };
            match self.view.submit_search_replacement(recipe) {
                Ok(()) => {
                    let operation = self.view.search_replacement_operation(key).expect("accepted original editor loan");
                    self.document.replacements[slot] = Some((key, operation));
                    let outcome =
                        self.search_panel.replacement_admitted(self.search.as_mut().unwrap(), acknowledgement.unwrap());
                    self.search_origin = None;
                    self.search_ime = None;
                    self.search_outcome(outcome);
                }
                Err(error) => {
                    if folder_action {
                        self.search_panel.folder_failed(error.to_string());
                        self.search_notice(self.search_panel.status().to_owned());
                    } else {
                        self.search_notice(format!("Replacement was not admitted: {error}"));
                    }
                }
            }
            return;
        }
        if let SearchAction::OpenFile { path, line_number, found, .. } = &action {
            // Original-byte ranges (notably UTF-16) are not logical UTF-8
            // endpoints. This reuses the indexed, deferred CLI line navigation.
            match self.view.open_search_result(path.clone(), *line_number, found.as_ref()) {
                Ok(there) => {
                    self.search_origin = Origin::capture(&self.view);
                    self.search_ime = None;
                    self.search_dirty = true;
                    let notice = if there { "" } else { LINE_IS_GONE };
                    let mut damage = self.view.set_notice(notice.into());
                    if self.view.compare.open {
                        // The comparison covers the text the result is in.
                        self.view.compare.close();
                        damage.full = true;
                    }
                    self.apply(damage);
                }
                Err(error) => self.search_notice(format!("Search result was not opened: {error}")),
            }
            return;
        }
        let result = match &action {
            SearchAction::Select { range, mode, .. } => {
                let editor = self.view.editor_mut().unwrap();
                let mut cursors =
                    if *mode == SelectionMode::AddCursor { editor.cursors().to_vec() } else { Vec::new() };
                cursors.push(kwil_view_model::Cursor { anchor: range.start, head: range.end, desired_column: None });
                let primary = cursors.len() - 1;
                editor.set_cursors(cursors, primary)
            }
            SearchAction::SeedSelections { cursors, primary, from_selection, .. } => {
                if *from_selection {
                    Ok(Damage::default())
                } else {
                    self.view.editor_mut().unwrap().set_cursors(
                        cursors
                            .iter()
                            .map(|cursor| kwil_view_model::Cursor {
                                anchor: cursor.anchor,
                                head: cursor.head,
                                desired_column: None,
                            })
                            .collect(),
                        *primary,
                    )
                }
            }
            SearchAction::OpenFile { .. } => {
                unreachable!("native folder action was consumed above")
            }
            SearchAction::FolderClosed { .. } => unreachable!(),
            SearchAction::Replace(_) => {
                unreachable!("owned recipe was consumed by worker admission")
            }
        };
        match result {
            Ok(damage) => {
                let damage = self.view.refresh_after_edit(damage);
                let acknowledged = self.search_panel.action_applied(self.search.as_mut().unwrap(), &self.view, &action);
                self.search_origin = Origin::capture(&self.view);
                let damage = self.wrap_model_damage(damage);
                self.apply(damage);
                self.keep_caret_visible();
                match acknowledged {
                    Ok(outcome) => self.search_outcome(outcome),
                    Err(error) => self.search_notice(error),
                }
            }
            Err(error) => self.search_notice(error.to_string()),
        }
    }
    /// The exact scalar receipt follows sealed editor installation. Interactive
    /// follow-up remains SearchPanel's normal document/key/revision mapping.
    pub(super) fn search_replacement_finished(
        &mut self,
        receipt: kwil_view_model::workspace_document::ExactReplacementReceipt,
    ) {
        let Some(session) = &mut self.search else {
            return;
        };
        let key = receipt.key;
        let Some(slot) = self.document.replacements.iter_mut().find(|slot| **slot == Some((key, receipt.operation)))
        else {
            self.document.live.failure =
                Some(kwil_view_model::document_worker::DocumentResultSettlementReason::ConsumerRefused);
            return;
        };
        *slot = None;
        let result = if receipt.succeeded {
            Ok(())
        } else {
            Err("replacement worker failed; original error retained in Workspace".into())
        };
        let outcome = self.search_panel.replacement_finished(session, &self.view, key, result);
        self.search_origin = Origin::capture(&self.view);
        match outcome {
            Ok(outcome) => self.search_outcome(outcome),
            Err(error) => self.search_notice(error),
        }
        if key.document_id == self.view.active_id().0 && self.view.editor().is_some() {
            self.keep_caret_visible();
        }
    }
    pub(super) fn search_key(&mut self, event: &HostKey<'_>) -> bool {
        if !self.search_focused() || self.menu.state.is_open() {
            return false;
        }
        if self.keys.is_none() {
            match kwil_core_commands::keymap::KeymapEngine::new(self.settings.keymap, &self.settings.bindings) {
                Ok(keys) => self.keys = Some(keys),
                Err(error) => {
                    self.search_notice(error.to_string());
                    return true;
                }
            }
        }
        use kwil_core_commands::vim::VimResult;
        let mapped = input::chord(&event.logical_key, self.mods).map(|chord| {
            let keys = self.keys.as_mut().unwrap();
            keys.set_context(kwil_core_commands::Context::Palette);
            let result = keys.feed(chord);
            (result, keys.suppresses_fallback())
        });
        match mapped {
            Some((VimResult::Pending, _)) => return true,
            Some((VimResult::Unbound, true)) => return true,
            Some((VimResult::Error(error), _)) => {
                self.search_notice(error);
                return true;
            }
            Some((VimResult::Command(call), _)) => {
                let input = match call.id {
                    "palette.cancel" => Some(SearchInput::Cancel),
                    "palette.accept" => Some(if self.search_panel.mode() == SearchMode::Files {
                        accept(&self.search_panel)
                    } else if (self.mods.control_key() || self.mods.super_key())
                        && self.search_panel.mode() == SearchMode::Replace
                    {
                        if self.mods.shift_key() { SearchInput::ReplaceAll } else { SearchInput::ReplaceNext }
                    } else if self.mods.shift_key() {
                        SearchInput::Previous
                    } else {
                        SearchInput::Next
                    }),
                    "palette.next" if self.search_panel.mode() == SearchMode::Files => Some(SearchInput::RowNext),
                    "palette.previous" if self.search_panel.mode() == SearchMode::Files => {
                        Some(SearchInput::RowPrevious)
                    }
                    "palette.next" => Some(SearchInput::Next),
                    "palette.previous" => Some(SearchInput::Previous),
                    "edit.backspace" => Some(SearchInput::Backspace),
                    "edit.delete" => Some(SearchInput::Delete),
                    "motion.left" => Some(SearchInput::Left),
                    "motion.right" => Some(SearchInput::Right),
                    "motion.lineStart" => Some(SearchInput::Home),
                    "motion.lineEnd" => Some(SearchInput::End),
                    "edit.selectAll" => Some(SearchInput::SelectAll),
                    _ => None,
                };
                if let Some(input) = input {
                    self.search_input(input);
                    return true;
                }
                match call.id {
                    "motion.wordBackward" => {
                        self.search_word_move(false);
                        return true;
                    }
                    "motion.wordForward" => {
                        self.search_word_move(true);
                        return true;
                    }
                    "edit.deleteWordBackward" => {
                        self.search_word_delete(false);
                        return true;
                    }
                    "edit.deleteWordForward" => {
                        self.search_word_delete(true);
                        return true;
                    }
                    _ => {}
                }
                if self.search_edit(call.id) {
                    return true;
                }
                if self.dispatch_search_call(&call) {
                    return true;
                }
                // A custom command retains its normal frontend/Vim adapter.
                self.close_search();
                self.palette_action(kwil_core_commands::palette::PaletteAction::Command(call.id));
                return true;
            }
            _ => {}
        }
        let ctrl = self.mods.control_key() || self.mods.super_key();
        if ctrl && !self.mods.alt_key() {
            match event.logical_key {
                Key::Named(NamedKey::Backspace) => {
                    self.search_word_delete(false);
                    return true;
                }
                Key::Named(NamedKey::Delete) => {
                    self.search_word_delete(true);
                    return true;
                }
                Key::Named(NamedKey::ArrowLeft) => {
                    self.search_word_move(false);
                    return true;
                }
                Key::Named(NamedKey::ArrowRight) => {
                    self.search_word_move(true);
                    return true;
                }
                _ => {}
            }
        }
        match input_for_key(&self.search_panel, event, self.mods) {
            Ok(Some(input)) => self.search_input(input),
            // Alt+F and F10 still open the menu bar above the panel.
            Ok(None) => {
                self.menu_key(None, event);
            }
            Err(error) => self.search_notice(error),
        }
        true
    }
    /// The text commands a search field has itself.
    fn search_edit(&mut self, command: &str) -> bool {
        match command {
            "edit.selectAll" => self.search_input(SearchInput::SelectAll),
            "edit.paste" => {
                let hwnd = self.gfx.as_ref().map_or(0, |gfx| gfx.hwnd);
                match clipboard::SystemClipboard(hwnd).get_text(kwil_view_model::search_session::INPUT_BYTES) {
                    Ok(Some(text)) => self.search_input(SearchInput::Text(&text)),
                    Ok(None) => {}
                    Err(error) => self.search_notice(error.to_string()),
                }
            }
            // The focused field (all of it), never the editor's selection.
            "edit.copy" | "edit.cut" => {
                let field = self.search_panel.field();
                let text = self.search_panel.text(field).0.to_owned();
                if self.copy_field_text(&text) && command == "edit.cut" {
                    self.search_input(SearchInput::SelectAll);
                    self.search_input(SearchInput::Backspace);
                }
            }
            _ => return false,
        }
        true
    }
    /// An Edit menu command acts on what has the keyboard: a search field, if
    /// it knows the command, or else the text, which gets the keyboard then.
    pub(super) fn search_menu_edit(&mut self, command: &str) -> bool {
        if !command.starts_with("edit.") || !self.search_focused() {
            return false;
        }
        if self.search_edit(command) {
            return true;
        }
        self.search_unfocus();
        false
    }
    fn search_word_move(&mut self, forward: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let field = self.search_panel.field();
        let (text, cursor) = self.search_panel.text(field);
        let text = text.to_owned();
        let target =
            if forward { input::next_word_boundary(&text, cursor) } else { input::prev_word_boundary(&text, cursor) };
        if target == cursor {
            return;
        }
        let (lo, hi) = if target < cursor { (target, cursor) } else { (cursor, target) };
        let steps = text[lo..hi].graphemes(true).count();
        for _ in 0..steps {
            self.search_input(if forward { SearchInput::Right } else { SearchInput::Left });
        }
    }
    fn search_word_delete(&mut self, forward: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let field = self.search_panel.field();
        let (text, cursor) = self.search_panel.text(field);
        let mut text = text.to_owned();
        let target =
            if forward { input::next_word_boundary(&text, cursor) } else { input::prev_word_boundary(&text, cursor) };
        if target == cursor {
            return;
        }
        let (start, end) = if forward { (cursor, target) } else { (target, cursor) };
        text.replace_range(start..end, "");
        let tail_steps = text[start..].graphemes(true).count();
        self.search_input(SearchInput::SelectAll);
        if text.is_empty() {
            self.search_input(SearchInput::Backspace);
        } else {
            self.search_input(SearchInput::Text(&text));
            for _ in 0..tail_steps {
                self.search_input(SearchInput::Left);
            }
        }
    }
    pub(super) fn capture_search_composition(&self) -> Option<Composition> {
        if self.search_unfocused || self.save_path.is_some() || self.settings_open() || self.menu.state.is_open() {
            return None;
        }
        Some(Composition { destination: self.search_panel.destination()?, origin: Origin::capture(&self.view)? })
    }
    pub(super) fn search_commit(&mut self, destination: Composition, text: &str) {
        if !destination.origin.matches(&self.view)
            || self.view.file_prompt().is_some()
            || self.settings_open()
            || self.menu.state.is_open()
        {
            self.search_notice("Search composition cancelled: its target changed".into());
            return;
        }
        self.search_origin = Origin::capture(&self.view);
        let result = if self.search_panel.destination() != Some(destination.destination) {
            Err("Search composition cancelled: its field or input changed".into())
        } else {
            match &mut self.search {
                Some(session) => self.search_panel.commit(session, &self.view, destination.destination, text),
                None => self.search_panel.deferred_input(SearchInput::Text(text)),
            }
        };
        match result {
            Ok(outcome) => self.search_outcome(outcome),
            Err(error) => self.search_notice(error),
        }
    }
    pub(super) fn search_mouse(&mut self) -> bool {
        use search_view::Click;
        // Whoever calls this: a covered control must never be pressed.
        if self.surface_at(self.pointer) != Layer::Search {
            return false;
        }
        let Some(rect) = self.search_area else { return false };
        if self.search_rect() != Some(rect) {
            if rect.contains(self.pointer) {
                self.search_dirty = true;
                self.request_frame();
                return true;
            }
            return false;
        }
        let click =
            search_view::click(&self.search_view, &self.search_panel, self.search.as_ref(), Some(rect), self.pointer);
        if matches!(click, Click::Outside) {
            return false;
        }
        self.search_focus();
        // Only rows of the result list know a double click.
        let row =
            if let Click::Input(SearchInput::Result(row @ ResultRow::Line { .. })) = click { Some(row) } else { None };
        if row.is_none() {
            self.click_count.clear();
        }
        match click {
            Click::Input(input) if row.is_some() => {
                let slop = (4.0 * self.ui.scale).round().max(1.0) as usize;
                let clicks = self.click_count.register(self.input_time(), self.pointer, slop);
                self.search_input(if clicks > 1 { SearchInput::OpenResult } else { input });
            }
            Click::Input(input) => self.search_input(input),
            Click::Clear => self.search_clear(),
            Click::Resize => {
                self.search_view.dock.drag = Some(self.pointer.1 - rect.y);
                self.search_dirty = true;
                self.request_frame();
            }
            Click::Inside | Click::Outside => {}
        }
        true
    }
    fn search_clear(&mut self) {
        for input in search_view::CLEAR_QUERY {
            self.search_input(input);
        }
    }
    fn search_focus(&mut self) {
        self.folder_focus(false);
        if std::mem::take(&mut self.search_unfocused) {
            self.search_dirty = true;
        }
        if let Some(keys) = &mut self.keys {
            self.search_panel.enter_context(keys);
        }
    }
    /// Press a control for assistive technology.
    pub(super) fn search_press(&mut self, target: search_view::Target) {
        self.search_focus();
        match target.input() {
            Some(input) => self.search_input(input),
            None if target == search_view::Target::Clear => self.search_clear(),
            None => {}
        }
    }
    /// Wheel over the search surface: the result list scrolls, the selection
    /// stays. A replacement preview moves its selection instead.
    pub(super) fn search_wheel(&mut self, steps: i64) {
        if self.search_panel.mode() != SearchMode::Files || steps == 0 {
            return;
        }
        let rows = self.search.as_ref().and_then(|session| Some(self.search_panel.tree(session)?.row_count()));
        if let Some(rows) = rows {
            let dock = &mut self.search_view.dock;
            let last = rows.saturating_sub(dock.visible) as i64;
            dock.scroll = (dock.scroll as i64 + steps).clamp(0, last) as usize;
            self.search_dirty = true;
            self.request_frame();
            return;
        }
        for _ in 0..steps.unsigned_abs().min(8) {
            self.search_input(if steps < 0 { SearchInput::RowPrevious } else { SearchInput::RowNext });
        }
    }
}

#[cfg(test)]
pub(crate) mod host_dispatch_tests {
    use super::*;
    use kwil_core_commands::{Binding, Context as KeyContext, Preset, keymap::KeymapEngine};
    use kwil_view_model::search_session::SearchStatus;
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    // No native event loop/window, font loading, catalogue, persistent settings
    // or storage startup. The production App and worker wake dispatch are used.
    pub(crate) fn host(text: &str) -> (App, Receiver<UserEvent>) {
        let (tx, rx) = mpsc::channel();
        let (external_open, inbox) = kwil_view_model::document_worker::external_open_channel(|| Ok(()));
        let mut view = Workspace::new(View::new(None)).unwrap();
        view.set_rows(3);
        view.execute("edit.insert", &CommandArgs { text: Some(text.into()), ..Default::default() }, 1).unwrap();
        let budget = kwil_view_model::visual_rows::AllocationBudget::default();
        let document = shutdown::Failure::admit(&budget).unwrap();
        let markdown = markdown_ui::Host::with_budget(&budget).unwrap();
        let frontend_document = view.active_id();
        let frontend_epoch = view.input_epoch();
        (
            App {
                smooth_scroll: Default::default(),
                accessibility: None,
                accessibility_dirty: true,
                themes: Default::default(),
                theme_hits: Vec::new(),
                startup_fonts: StartupFonts { editor_ready: true, chrome_ready: true, finished: true },
                about: Default::default(),
                markdown,
                context: Default::default(),
                hex: Default::default(),
                wrap: wrap_ui::Host::with_budget(budget),
                language_picker: Default::default(),
                context_area: None,
                logs: Default::default(),
                logs_ime: None,
                search: None,
                search_panel: Default::default(),
                search_origin: None,
                search_ime: None,
                search_dirty: false,
                search_unfocused: false,
                search_area: None,
                compare_hover_row: None,
                last_gutter_cols: gutter_cols_for_lines(None),
                last_cursor_row: None,
                last_bracket_rows: None,
                search_view: Default::default(),
                folder: folder_ui::Host::new(&HostProxy::Test(tx.clone())),
                goto: None,
                goto_epoch: 0,
                goto_reveal: None,
                highlighting: None,
                document,
                palette: None,
                palette_dirty: false,
                palette_area: None,
                desktop_window: None,
                desktop_dispatch: false,
                pending_resize: None,
                resize_ready_at: None,
                window_placement: None,
                window_normal: None,
                window_latest: None,
                window_placement_loaded: true,
                window_touched: false,
                file_dialogs: Default::default(),
                close_dialog: None,
                settings_view: Default::default(),
                palette_view: Default::default(),
                prompt_view: Default::default(),
                welcome: Default::default(),
                welcome_view: Default::default(),
                welcome_worker: None,
                file_types: None,
                registration_path: None,
                registration_starting: false,
                registration_prep: None,
                command_line: Default::default(),
                settings_panel: None,
                settings_epoch: 0,
                settings_file_pending: false,
                settings_toggle_pending: false,
                view,
                frontend_document,
                frontend_epoch,
                opts: GuiOptions::default(),
                proxy: HostProxy::Test(tx),
                on_first_frame: None,
                on_external_ready: None,
                external_open: Some(external_open),
                external_inbox: inbox,
                external_activate: Default::default(),
                external_wake_seq: Default::default(),
                external_activate_calls: std::cell::Cell::new(0),
                font_thread: None,
                font_size: None,
                font: None,
                gfx: None,
                size: (800, 600),
                mods: ModifiersState::empty(),
                pending: Default::default(),
                error: None,
                horizontal: 0,
                wheel: Default::default(),
                overlay_wheel: Default::default(),
                pointer: (0, 0),
                last_cursor: std::cell::Cell::new(None),
                click_count: Default::default(),
                drag: None,
                started: Instant::now(),
                composing: false,
                ime_destination: None,
                selecting: false,
                aids: Default::default(),
                box_drag: None,
                text_drag: Default::default(),
                edge_scroll_at: None,
                close_pending: false,
                save_path: None,
                keys: None,
                settings: Settings::default(),
                zoom: Default::default(),
                policy: RenderPolicy::new(Default::default(), false),
                on_event: Box::new(|_| {}),
                #[cfg(feature = "gpu")]
                gpu: None,
                #[cfg(feature = "gpu")]
                gpu_started: false,
                presenter_gpu: false,
                font_loading: false,
                font_reload_pending: false,
                redraw_requested: false,
                settings_loaded: false,
                body_pixels: Vec::new(),
                horizontal_extent_cache: std::cell::Cell::new([None; 2]),
                chrome_frame: None,
                chrome_dirty: false,
                ui: Default::default(),
                ui_font: None,
                ui_font_thread: None,
                ui_font_size: None,
                ui_font_jobs: Default::default(),
                ui_fallback: Default::default(),
                menu: Default::default(),
                menu_area: None,
                menu_dirty: false,
                hover: chrome::Hover::None,
                tab_drag: None,
                status_hits: Vec::new(),
                compare_header: Default::default(),
                window_title: String::new(),
                #[cfg(feature = "frame-harness")]
                metrics: Default::default(),
            },
            rx,
        )
    }
    pub(crate) fn press(app: &mut App, key: Key, text: Option<&str>, mods: ModifiersState) {
        app.mods = mods;
        app.key_after_settings(None, &HostKey { logical_key: key, text, repeat: false });
    }
    fn ctrl(app: &mut App, c: &str) {
        press(app, Key::Character(c.into()), None, ModifiersState::CONTROL);
    }
    pub(crate) fn named(app: &mut App, key: NamedKey, shift: bool) {
        press(app, Key::Named(key), None, if shift { ModifiersState::SHIFT } else { ModifiersState::empty() });
    }
    #[test]
    fn escape_ends_the_find_card_then_a_begun_command_then_the_extra_cursors() {
        use kwil_core_commands::Preset;
        let begun = [(Preset::VsCode, vec!["ctrl+k"]), (Preset::Vim, vec!["d", "3", "\"", "g", ":"])];
        for (preset, begun) in begun {
            let (mut app, _rx) = host("one\ntwo\nthree");
            app.settings.keymap = preset;
            let place = |app: &mut App, heads: &[u64]| {
                let cursors = heads.iter().map(|at| kwil_view_model::Cursor::caret(*at)).collect();
                app.view.editor_mut().unwrap().set_cursors(cursors, heads.len() / 2).unwrap();
            };
            let state = |app: &App| (app.search_panel.is_open(), app.view.editor().unwrap().cursors().len());
            for heads in [&[4][..], &[0, 4, 8]] {
                place(&mut app, heads);
                // With the keyboard in it, Escape closes either search.
                for search in ["search.find", "search.findInFiles"] {
                    assert!(app.dispatch_search(search));
                    named(&mut app, NamedKey::Escape, false);
                    assert_eq!(state(&app), (false, heads.len()), "{preset:?} {search}");
                }
                // With the keyboard in the text it closes the card, which covers text.
                assert!(app.dispatch_search("search.find"));
                app.search_unfocus();
                named(&mut app, NamedKey::Escape, false);
                assert_eq!(state(&app), (false, heads.len()), "{preset:?}");
                // The docked search covers nothing and stays.
                assert!(app.dispatch_search("search.findInFiles"));
                app.search_unfocus();
                named(&mut app, NamedKey::Escape, false);
                assert_eq!(state(&app), (true, 1), "{preset:?}");
                app.dispatch_search("search.findInFiles");
                named(&mut app, NamedKey::Escape, false);
                assert!(!app.search_panel.is_open());
            }
            place(&mut app, &[0, 4, 8]);
            for keys in &begun {
                let (key, mods) = keys
                    .strip_prefix("ctrl+")
                    .map_or((*keys, ModifiersState::empty()), |key| (key, ModifiersState::CONTROL));
                press(&mut app, Key::Character(key.into()), mods.is_empty().then_some(key), mods);
                named(&mut app, NamedKey::Escape, false);
                assert_eq!(state(&app), (false, 3), "{preset:?}: {keys} is cancelled first");
            }
            named(&mut app, NamedKey::Escape, false);
            assert_eq!(state(&app), (false, 1));
            assert_eq!(app.view.editor().unwrap().primary_cursor().head, 4, "the main cursor stays");
            assert_eq!(bytes(&app), b"one\ntwo\nthree");
        }
    }

    pub(crate) fn text(app: &mut App, value: &str) {
        for c in value.chars() {
            let text = c.to_string();
            press(app, Key::Character(text.clone().into()), Some(&text), ModifiersState::empty());
        }
    }
    pub(crate) fn finish(app: &mut App, rx: &Receiver<UserEvent>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.search_panel.is_pending() {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("the real worker must wake the actual GUI host within five seconds");
            dispatch(app, event);
        }
    }
    fn dispatch(app: &mut App, event: UserEvent) {
        match event {
            UserEvent::SearchReady => app.search_ready(),
            UserEvent::DocumentReady => {
                app.document_ready();
                crate::document_ui::fixtures::publish(app);
            }
            UserEvent::WrapReady => {
                app.wrap_ready();
                app.wrap_run_waiting(None);
            }
            UserEvent::FolderReady => app.folder_ready(),
            UserEvent::MarkdownReady(completion) => app.markdown_ready(*completion),
            UserEvent::LogReady => app.logs_ready(),
            UserEvent::PaletteRoot(Ok(root)) => app.set_search_root(root),
            _ => panic!("unexpected headless event"),
        }
    }
    pub(crate) fn until(app: &mut App, rx: &Receiver<UserEvent>, ready: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(app) {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("bounded real document worker wake");
            dispatch(app, event);
        }
    }
    pub(crate) fn worker_host(value: &str) -> (App, Receiver<UserEvent>, std::path::PathBuf) {
        let (mut app, rx) = host("");
        let root = crate::test_support::directory("kwil-replace-host").unwrap();
        app.start_document_at(Some(root.clone()));
        assert!(app.document.live.transport.is_some());
        until(&mut app, &rx, |app| app.view.recovery_ready() && app.view.editor().is_some());
        app.view.execute("edit.insert", &CommandArgs { text: Some(value.into()), ..Default::default() }, 1).unwrap();
        app.view.sync_all();
        until(&mut app, &rx, |app| {
            app.view.recovery_notice().is_none() && !app.view.editor().unwrap().has_pending_edit_receipt()
        });
        app.start_search();
        (app, rx, root)
    }
    pub(crate) fn worker_stop(mut app: App, rx: Receiver<UserEvent>, root: std::path::PathBuf) {
        until(&mut app, &rx, |app| {
            !app.view.search_replacement_pending()
                && app.view.editor().is_none_or(|editor| !editor.has_pending_edit_receipt())
        });
        crate::document_ui::fixtures::settle_app(app);
        drop(rx);
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("kwil-replace-host-"));
        std::fs::remove_dir_all(root).unwrap();
    }
    fn bytes(app: &App) -> Vec<u8> {
        let snapshot = app.view.editor().unwrap().document().snapshot();
        snapshot.chunks(0..snapshot.len()).unwrap().flat_map(|chunk| chunk.unwrap().to_vec()).collect()
    }
    fn replace_query(app: &mut App, rx: &Receiver<UserEvent>, query_text: &str, replacement: &str) {
        ctrl(app, "h");
        assert_eq!(app.search_panel.mode(), SearchMode::Replace);
        query(app, query_text);
        finish(app, rx);
        app.search_input(SearchInput::Focus(SearchField::Replacement));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text(replacement));
        assert!(app.search_panel.can_replace());
    }
    fn stop(app: App) {
        crate::document_ui::fixtures::settle_app(app);
    }
    fn query(app: &mut App, value: &str) {
        ctrl(app, "a");
        text(app, value);
    }
    fn folder_query(app: &mut App, value: &str) {
        app.search_input(SearchInput::Focus(SearchField::Query));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text(value));
    }
    /// Record the dock's rows without a font, one pixel each. Tests that need
    /// real geometry draw the panel instead.
    fn paint_folder(app: &mut App) -> Rect {
        let rect = app.search_rect().expect("minimum folder geometry");
        app.search_view.paint_test_rows(&app.search_panel, app.search.as_ref(), rect);
        app.search_view.dock.visible = rect.h;
        app.search_area = Some(rect);
        rect
    }
    fn results(app: &App) -> &kwil_view_model::search_results::ResultTree {
        app.search_panel.tree(app.search.as_ref().unwrap()).expect("grouped folder results")
    }
    /// File header and lines of the grouped list, as the panel would show them.
    fn shown(app: &App) -> Vec<String> {
        let tree = results(app);
        let row = |row| tree.describe(row, |path| app.search_panel.result_path(path)).unwrap();
        tree.rows(0, usize::MAX).into_iter().map(row).collect()
    }
    fn click_row(app: &mut App, row: usize) {
        let rect = paint_folder(app);
        app.pointer = (rect.x, rect.y + row);
        assert!(app.search_mouse());
    }
    fn row_of(app: &App, text: &str) -> usize {
        shown(app).iter().position(|row| row == text).unwrap_or_else(|| panic!("no row {text}"))
    }
    fn opened(app: &App, path: &std::path::Path) -> bool {
        app.view.editor().is_some_and(|editor| editor.document().path() == Some(path))
    }
    fn folder_tree(root: &std::path::Path) -> std::path::PathBuf {
        let tree = root.join("tree");
        std::fs::create_dir_all(tree.join(".git")).unwrap();
        tree
    }
    #[test]
    fn actual_host_folder_commands_stream_filters_and_cancel() {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        std::fs::write(folder.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(folder.join("ignored.txt"), "needle\n").unwrap();
        std::fs::write(folder.join("skip.txt"), "needle\n").unwrap();
        std::fs::write(folder.join("not-included.rs"), "needle\n").unwrap();
        let content = (0..600).map(|line| format!("needle {line}\n")).collect::<String>();
        assert!(content.len() < 1_000_000);
        std::fs::write(folder.join("結果.txt"), content).unwrap();
        app.set_search_root(folder.clone());
        assert!(app.dispatch_search("search.findInFiles"));
        assert_eq!(app.search_panel.mode(), SearchMode::Files);
        assert!(app.dispatch_search("search.setInclude"));
        app.search_input(SearchInput::Text("*.txt"));
        assert!(app.dispatch_search("search.setExclude"));
        app.search_input(SearchInput::Text("skip.txt"));
        folder_query(&mut app, "needle");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut streamed = false;
        while app.search_panel.is_pending() {
            let event =
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("bounded folder stream");
            dispatch(&mut app, event);
            streamed |= app.search_panel.is_pending() && !results(&app).is_empty();
        }
        assert!(streamed, "rows arrive before completion on the actual four-event GUI drain");
        assert_eq!(app.search_panel.count(), (600, true), "include/exclude and gitignore remain backend-owned");
        assert_eq!(app.search_panel.status(), "600 results in 1 file");
        assert_eq!(results(&app).files()[0].lines.len(), 600, "no page of a fast stream is lost");
        assert_eq!(app.view.notice(), "", "the status bar does not repeat what the panel shows");
        let key = app.search.as_ref().unwrap().key();
        app.dispatch_search("search.setInclude");
        assert_eq!(app.search_panel.field(), SearchField::Include);
        app.dispatch_search("search.setExclude");
        assert_eq!(app.search_panel.field(), SearchField::Exclude);
        assert_eq!(app.search.as_ref().unwrap().key(), key, "focusing controls does not rescan");
        app.search_panel.set_page_rows(20);
        named(&mut app, NamedKey::ArrowDown, false);
        named(&mut app, NamedKey::PageDown, false);
        assert_eq!(results(&app).selected(), Some(ResultRow::Line { file: 0, line: 20 }), "a page is what is visible");
        named(&mut app, NamedKey::End, false);
        assert_eq!(results(&app).selected(), Some(ResultRow::Line { file: 0, line: 599 }));
        assert!(app.dispatch_search("search.replaceInFiles"));
        assert_eq!(app.search_panel.field(), SearchField::Replacement);
        assert_eq!(bytes(&app), b"", "opening folder replacement waits for explicit preview and apply");
        app.search_input(SearchInput::Cancel);
        assert!(!app.search_panel.is_open());
        assert!(app.search_panel.results().is_empty());
        assert!(app.search.as_ref().unwrap().state().tree.as_ref().unwrap().is_empty());
        // Restart/cancel while results and spool pages are still retiring.
        for _ in 0..12 {
            app.dispatch_search("search.findInFiles");
            folder_query(&mut app, "needle");
            app.search_input(SearchInput::Cancel);
        }
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_folder_enter_click_and_f4_open_native_lines_and_keep_the_list() {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        let path = folder.join("検索-🦊.txt");
        let other = folder.join("zz.txt");
        std::fs::write(&path, "before\nneedle first\nbetween\nneedle second\n").unwrap();
        std::fs::write(&other, "needle third\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        assert_eq!(
            shown(&app),
            [
                "zz.txt, 1 result",
                "Line 1: needle third",
                "検索-🦊.txt, 2 results",
                "Line 2: needle first",
                "Line 4: needle second",
            ]
        );
        let key = app.search.as_ref().unwrap().key();
        // A single click opens the line; the keyboard stays in the list.
        let row = row_of(&app, "Line 4: needle second");
        click_row(&mut app, row);
        until(&mut app, &rx, |app| opened(app, &path));
        let head = |app: &App| app.view.editor().unwrap().primary_cursor().head;
        assert_eq!(head(&app), "before\nneedle first\nbetween\n".len() as u64);
        assert!(app.search_focused() && app.search_panel.list_focused());
        assert_eq!(app.search.as_ref().unwrap().key(), key, "opening a tab leaves the folder session alive");
        assert_eq!(app.search_panel.text(SearchField::Query).0, "needle");
        // Arrows select without opening, Enter opens and continues in the text.
        named(&mut app, NamedKey::ArrowUp, false);
        assert_eq!(head(&app), "before\nneedle first\nbetween\n".len() as u64);
        named(&mut app, NamedKey::Enter, false);
        until(&mut app, &rx, |app| head(app) == "before\n".len() as u64);
        assert!(app.search_panel.is_open() && !app.search_focused(), "Enter moves the keyboard to the text");
        // F4 from the text walks on and leaves the keyboard there.
        named(&mut app, NamedKey::F4, false);
        until(&mut app, &rx, |app| head(app) == "before\nneedle first\nbetween\n".len() as u64);
        assert!(!app.search_focused());
        named(&mut app, NamedKey::F4, false);
        until(&mut app, &rx, |app| opened(app, &other));
        named(&mut app, NamedKey::F4, true);
        until(&mut app, &rx, |app| opened(app, &path));
        // The second click of a double click does what Enter does.
        app.click_count.clear();
        click_row(&mut app, row);
        assert!(app.search_focused());
        click_row(&mut app, row);
        assert!(!app.search_focused(), "a double click continues in the text");
        assert!(app.search_panel.is_open());
        // Clicking a file header folds it and opens nothing.
        let header = row_of(&app, "zz.txt, 1 result");
        click_row(&mut app, header);
        assert_eq!(shown(&app).len(), 4);
        assert!(app.search_panel.list_focused());
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_folder_rejected_input_keeps_the_results_usable() {
        let (mut app, rx, root) = worker_host("origin");
        let folder = folder_tree(&root);
        let path = folder.join("retained.txt");
        std::fs::write(&path, "before\nneedle\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        let origin = app.view.active_id();
        let key = app.search.as_ref().unwrap().key();
        let too_long = "x".repeat(kwil_view_model::search_session::INPUT_BYTES + 1);
        for input in [SearchInput::ReplaceAll, SearchInput::Text(&too_long)] {
            paint_folder(&mut app);
            app.search_input(input);
            assert_eq!(app.search.as_ref().unwrap().key(), key, "rejected input never resubmits the completed query");
            assert_eq!(app.search_panel.count(), (1, true));
            assert_eq!(app.search_panel.text(SearchField::Query).0, "needle");
            assert!(matches!(app.search_panel.message(), Some((_, true))), "the panel says why");
            assert_eq!(shown(&app), ["retained.txt, 1 result", "Line 2: needle"]);
            assert_eq!(app.view.active_id(), origin);
        }
        named(&mut app, NamedKey::Enter, false);
        until(&mut app, &rx, |app| opened(app, &path));
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 7);
        assert_eq!(app.search.as_ref().unwrap().key(), key, "opening needs no rescan");
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_folder_utf16_and_native_root_are_not_lossy_navigation_authority() {
        let (mut app, rx, root) = worker_host("");
        let tree = folder_tree(&root);
        #[cfg(all(unix, not(target_os = "macos")))]
        let tree = {
            use std::os::unix::ffi::OsStringExt;
            let native = tree.join(std::ffi::OsString::from_vec(b"native-\xff".to_vec()));
            std::fs::create_dir(&native).unwrap();
            native
        };
        #[cfg(target_os = "macos")]
        let tree = {
            // APFS rejects invalid UTF-8 path components. Keep the real
            // UTF-16/open workflow here; synthetic lossy roots are exercised
            // without filesystem access by the separate authority control.
            let native = tree.join("native-検索-🦊");
            std::fs::create_dir(&native).unwrap();
            native
        };
        #[cfg(windows)]
        let tree = {
            use std::os::windows::ffi::OsStringExt;
            let native = tree.join(std::ffi::OsString::from_wide(&[110, 97, 116, 105, 118, 101, 45, 0xd800]));
            std::fs::create_dir(&native).unwrap();
            native
        };
        let path = tree.join("utf16.txt");
        let content = "あいう\nneedle\n";
        let encoded: Vec<u8> =
            [0xff, 0xfe].into_iter().chain(content.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&path, encoded).unwrap();
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        assert!(app.search_panel.status().contains("root"), "a query waits for ROOT's off-UI root delivery");
        app.set_search_root(tree.clone());
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (1, true));
        let rows = ["utf16.txt, 1 result", "Line 2: needle"];
        assert_eq!(shown(&app), rows, "native request root is stripped before display decoding");
        let page_key = app.search.as_ref().unwrap().key();
        #[cfg(not(target_os = "macos"))]
        {
            app.search_input(SearchInput::Focus(SearchField::Root));
            app.search_input(SearchInput::End);
            let native_key = app.search.as_ref().unwrap().key();
            let root_display = app.search_panel.text(SearchField::Root).0.to_owned();
            app.search_input(SearchInput::Text("rejected-partial-edit"));
            assert_eq!(app.search_panel.text(SearchField::Root).0, root_display);
            assert_eq!(app.search.as_ref().unwrap().key(), native_key);
            assert_eq!(shown(&app), rows, "rejected native-root editing preserves the completed list");
        }
        app.search_input(SearchInput::Focus(SearchField::Query));
        let target = results(&app).target(ResultRow::Line { file: 0, line: 0 }).expect("a line to open");
        assert_eq!((target.0, target.1.start, target.2), (path.as_path(), 10, 2));
        named(&mut app, NamedKey::Enter, false);
        until(&mut app, &rx, |app| {
            app.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path()))
        });
        assert_eq!(
            app.view.editor().unwrap().primary_cursor().head,
            "あいう\n".len() as u64,
            "UTF-16 original offset is not a logical UTF-8 offset"
        );
        assert_eq!(app.search_panel.count(), (1, true));
        assert_eq!(app.search.as_ref().unwrap().key(), page_key, "opening preserves the folder query generation");
        assert_eq!(shown(&app), rows, "the list stays available on every platform");
        // Editing the display explicitly opts into the typed replacement path.
        app.search_input(SearchInput::Focus(SearchField::Root));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text(root.to_str().unwrap()));
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.text(SearchField::Root).0, root.to_str().unwrap());
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_folder_synthetic_lossy_root_edits_preserve_authority_without_filesystem() {
        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(b"native-\xff".to_vec())
        };
        #[cfg(windows)]
        let name = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[110, 97, 116, 105, 118, 101, 45, 0xd800])
        };
        // Construct native paths only: neither path is materialized or sent
        // to a worker, including on macOS where APFS cannot store this name.
        let native = std::env::temp_dir().join(name);
        assert!(native.to_str().is_none());
        let (mut app, _rx) = host("");
        app.set_search_root(native.clone());
        app.dispatch_search("search.findInFiles");
        app.search_input(SearchInput::Focus(SearchField::Root));
        app.search_input(SearchInput::End);
        let display = app.search_panel.text(SearchField::Root).0.to_owned();
        for input in [SearchInput::Text("partial"), SearchInput::Backspace, SearchInput::Delete] {
            app.search_input(input);
            assert_eq!(app.search_panel.text(SearchField::Root).0, display);
            assert!(app.search_panel.status().contains("cannot be edited"));
            assert!(app.search.is_none(), "synthetic native paths never reach filesystem workers");
        }
        // Rejected partial edits must not claim text ownership: another typed
        // root delivery can still replace the intact native authority.
        let next_native = native.join("next-root");
        app.set_search_root(next_native.clone());
        assert_eq!(app.search_panel.text(SearchField::Root).0, next_native.to_string_lossy().as_ref());
        let explicit = std::env::temp_dir().join("explicit-root").to_string_lossy().into_owned();
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text(&explicit));
        app.set_search_root(native);
        assert_eq!(
            app.search_panel.text(SearchField::Root).0,
            explicit,
            "only an explicit full edit transfers path authority to text"
        );
        assert!(app.search.is_none());
    }

    #[test]
    fn actual_host_folder_rejects_stale_query_geometry_and_cursor_actions() {
        let (mut app, rx, root) = worker_host("origin");
        let folder = folder_tree(&root);
        std::fs::write(folder.join("hit.txt"), "needle\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        let origin = app.view.active_id();
        let rect = paint_folder(&mut app);
        app.pointer = (rect.x, rect.y + 1);
        app.size.0 += 10;
        app.search_mouse();
        assert_eq!(app.view.active_id(), origin, "resized geometry is fenced");
        app.size.0 -= 10;
        let line = ResultRow::Line { file: 0, line: 0 };
        for stale_cursor in [true, false] {
            app.search_origin = Origin::capture(&app.view);
            let outcome =
                app.search_panel.input(app.search.as_mut().unwrap(), &app.view, SearchInput::Result(line)).unwrap();
            let action = outcome.action.expect("a current row opens");
            if stale_cursor {
                app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(1)], 0).unwrap();
            } else {
                folder_query(&mut app, "absent");
            }
            app.search_action(action);
            assert_eq!(app.view.active_id(), origin);
            assert!(app.view.notice().contains("cancelled"));
        }
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (0, true));
        assert_eq!(app.search_panel.status(), "No results");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        app.search_input(SearchInput::Focus(SearchField::Root));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text("relative-root"));
        assert!(matches!(app.search_panel.message(), Some((_, true))));
        click_row(&mut app, 1);
        named(&mut app, NamedKey::Enter, false);
        named(&mut app, NamedKey::F4, false);
        assert_eq!(app.view.active_id(), origin, "a rejected root makes the old rows inert");
        worker_stop(app, rx, root);
    }
    #[cfg(windows)]
    #[test]
    fn actual_host_folder_painted_widget_click_opens_its_visible_native_row() {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        let path = folder.join("painted.txt");
        std::fs::write(&path, "before\nneedle\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        draw_dock(&mut app);
        let row = app
            .search_view
            .painted(search_view::Target::Result(ResultRow::Line { file: 0, line: 0 }))
            .expect("the actual panel paints a result hit target");
        assert!(row.w > app.ui.dip(100.0) && row.h >= app.ui.dip(20.0));
        assert!(app.search_area.unwrap().contains((row.x, row.y)));
        app.pointer = (row.x + row.w / 2, row.y + row.h / 2);
        app.search_mouse();
        until(&mut app, &rx, |app| opened(app, &path));
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 7);
        assert!(app.search_panel.is_open());
        worker_stop(app, rx, root);
    }
    #[cfg(windows)]
    fn draw_dock(app: &mut App) -> Rect {
        let mut font = font::UiFont::load(app.ui.text_px()).expect("Windows chrome test face");
        let mut pixels = vec![0; app.size.0 * app.size.1];
        let area = app.search_rect().expect("room for the panel");
        search_dock::draw(
            &app.search_panel,
            app.search.as_ref(),
            &mut pixels,
            app.size.0,
            &mut font,
            &theme_ui::chrome(),
            &app.ui,
            area,
            &mut app.search_view,
        );
        app.search_area = Some(area);
        area
    }
    #[cfg(windows)]
    #[test]
    fn docked_list_lays_out_only_visible_rows_and_the_wheel_scrolls_it() {
        use search_view::Target;
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        std::fs::write(folder.join("many.txt"), "needle\n".repeat(3000)).unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.status(), "3,000 results in 1 file");
        let painted = |app: &App| -> Vec<ResultRow> {
            app.search_view
                .hits
                .iter()
                .filter_map(|(_, target)| if let Target::Result(row) = target { Some(*row) } else { None })
                .collect()
        };
        app.size = (800, 420);
        draw_dock(&mut app);
        assert_eq!(app.search_view.dock.visible, 3, "a small window still shows three rows");
        app.size = (800, 600);
        draw_dock(&mut app);
        let visible = app.search_view.dock.visible;
        assert!((4..40).contains(&visible));
        assert_eq!(painted(&app).len(), visible, "3,001 rows, one window of them");
        app.search_wheel(100);
        draw_dock(&mut app);
        assert_eq!(painted(&app)[0], ResultRow::Line { file: 0, line: 99 });
        assert_eq!(results(&app).selected(), None, "the wheel moves the view, not the selection");
        app.search_wheel(1_000_000);
        draw_dock(&mut app);
        assert_eq!(painted(&app).last(), Some(&ResultRow::Line { file: 0, line: 2999 }));
        // Moving the selection brings it back into view.
        named(&mut app, NamedKey::ArrowDown, false);
        draw_dock(&mut app);
        assert!(painted(&app).contains(&ResultRow::Line { file: 0, line: 0 }));
        worker_stop(app, rx, root);
    }
    const DOCUMENT: &str =
        "needle beginning\nline two\nline three\nline four\nline five\nline six\nline seven\nneedle ending\nlast line";

    #[test]
    fn actual_host_goto_reveals_long_line_and_stale_scaled_hit_geometry_is_inert() {
        let (mut app, _) = host(&"x".repeat(512));
        ctrl(&mut app, "g");
        text(&mut app, "1:400");
        named(&mut app, NamedKey::Enter, false);
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 399);
        assert_eq!(app.horizontal, 399, "the same host reveal path must move the cached horizontal window");
        assert_eq!(app.view.line_offset(0), 399);
        ctrl(&mut app, "f");
        for scale in [1.0, 1.25, 1.5, 2.0] {
            app.ui = chrome::Metrics::new(scale);
            let rect = app.search_rect().unwrap();
            assert!(rect.y >= app.body_area().y && rect.x + rect.w <= app.size.0 && rect.y + rect.h <= app.size.1);
        }
        app.search_area = app.search_rect();
        app.pointer = (app.search_area.unwrap().x + 2, app.search_area.unwrap().y + 2);
        app.size = (300, 200);
        app.search_mouse();
        assert!(app.search_panel.is_open(), "a click against an old scaled card cannot dismiss or activate it");
        assert!(app.search_dirty);
    }

    #[test]
    fn actual_host_ctrl_f_typing_worker_enter_f3_previous_and_reveal() {
        let (mut app, rx) = host(DOCUMENT);
        app.start_search();
        let revision = app.view.editor().unwrap().document().revision();
        ctrl(&mut app, "f");
        assert!(app.search_panel.is_open(), "fails if the real keymap call still falls through to Editor");
        text(&mut app, "needle");
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (2, true));
        assert_eq!(
            app.view.editor().unwrap().document().revision(),
            revision,
            "query typing must never edit the buffer"
        );
        named(&mut app, NamedKey::Enter, false);
        finish(&mut app, &rx);
        assert_eq!(app.view.editor().unwrap().primary_cursor().selection(), 0..6);
        assert_eq!(app.view.top(), 0);
        assert!(
            !app.search_panel.highlight_columns(&app.view, 0, 80).is_empty(),
            "cached hit marks reach the visible row"
        );
        named(&mut app, NamedKey::F3, false);
        finish(&mut app, &rx);
        assert_eq!(
            app.view.editor().unwrap().byte_position(app.view.editor().unwrap().primary_cursor().anchor).unwrap().0,
            7
        );
        assert!(app.view.top() > 0, "the selected match must be revealed beyond the old viewport");
        named(&mut app, NamedKey::F3, true);
        finish(&mut app, &rx);
        assert_eq!(
            app.view.editor().unwrap().primary_cursor().selection(),
            0..6,
            "previous starts before selection, not its end"
        );
        named(&mut app, NamedKey::Enter, true);
        finish(&mut app, &rx);
        assert!(app.view.editor().unwrap().primary_cursor().anchor > 6, "previous wraps to final hit");
        named(&mut app, NamedKey::Escape, false);
        assert!(!app.search_panel.is_open());
        assert!(app.search_panel.visible_hits(app.view.active_id(), revision).is_empty());
        stop(app);
    }
    #[test]
    fn early_find_retains_input_and_early_ctrl_g_does_not_wait_for_palette_root() {
        let (mut app, rx) = host(DOCUMENT);
        assert!(app.palette.is_none());
        ctrl(&mut app, "f");
        text(&mut app, "needle");
        assert!(app.search_panel.is_open());
        assert_eq!(app.search_panel.text(SearchField::Query).0, "needle");
        assert!(!app.menu_available().search, "menu enables only when host is ready");
        app.start_search();
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (2, true));
        assert!(app.menu_available().search);
        ctrl(&mut app, "g");
        assert!(app.palette_open() && app.goto.is_some());
        assert!(!app.search_panel.is_open());
        assert!(app.palette.is_none(), "no catalogue worker is constructed by Ctrl+G");
        text(&mut app, "8:4");
        named(&mut app, NamedKey::Enter, false);
        assert_eq!(app.view.status_position(), Some((7, 3)));
        assert!(app.view.top() <= 7 && app.view.top() + app.view.rows() as u64 > 7);
        assert!(!app.palette_open());
        ctrl(&mut app, "g");
        text(&mut app, "2:2");
        named(&mut app, NamedKey::Escape, false);
        assert_eq!(app.view.status_position(), Some((7, 3)), "Escape must not execute the pending line intent");
        stop(app);
    }
    #[test]
    fn real_host_case_word_regex_selection_controls_and_errors() {
        let (mut app, rx) = host("Needle needle needles");
        app.start_search();
        ctrl(&mut app, "f");
        text(&mut app, "needle");
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (3, true));
        press(&mut app, Key::Character("c".into()), None, ModifiersState::ALT);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (2, true));
        press(&mut app, Key::Character("w".into()), None, ModifiersState::ALT);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (1, true));
        press(&mut app, Key::Character("r".into()), None, ModifiersState::ALT);
        query(&mut app, "[");
        finish(&mut app, &rx);
        assert_eq!(app.search.as_ref().unwrap().state().status, SearchStatus::Failed);
        assert!(!app.search_panel.status().is_empty());
        query(&mut app, "needle");
        finish(&mut app, &rx);
        app.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 7, head: 13, desired_column: None }], 0)
            .unwrap();
        press(&mut app, Key::Character("s".into()), None, ModifiersState::ALT);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (1, true));
        stop(app);
    }
    #[test]
    fn host_respects_tombstones_custom_chords_cmd_and_vim_modes() {
        for preset in [Preset::VsCode, Preset::NotepadPlusPlus, Preset::Vim] {
            let (mut app, rx) = host("needle");
            app.settings.keymap = preset;
            app.start_search();
            press(&mut app, Key::Character("f".into()), None, ModifiersState::SUPER);
            assert!(app.search_panel.is_open());
            text(&mut app, "needle");
            finish(&mut app, &rx);
            let mode = app.keys.as_ref().unwrap().mode();
            let bindings = [
                Binding { keys: "f3".into(), command: String::new(), context: None, mode: None },
                Binding {
                    keys: "ctrl+k ctrl+s".into(),
                    command: "search.toggleCase".into(),
                    context: Some(KeyContext::Palette),
                    mode: None,
                },
            ];
            app.keys = Some(KeymapEngine::new(preset, &bindings).unwrap());
            let key = app.search.as_ref().unwrap().key();
            named(&mut app, NamedKey::F3, false);
            assert_eq!(app.search.as_ref().unwrap().key(), key, "F3 tombstone suppresses raw search fallback");
            ctrl(&mut app, "k");
            ctrl(&mut app, "s");
            finish(&mut app, &rx);
            assert!(
                app.search_panel.options().case_sensitive,
                "opening the search context must not clear each chord prefix"
            );
            named(&mut app, NamedKey::Escape, false);
            assert_eq!(app.keys.as_ref().unwrap().mode(), mode);
            app.keys = Some(
                KeymapEngine::new(
                    preset,
                    &[Binding { keys: "ctrl+f".into(), command: String::new(), context: None, mode: None }],
                )
                .unwrap(),
            );
            ctrl(&mut app, "f");
            assert!(!app.search_panel.is_open());
            press(&mut app, Key::Character("g".into()), None, ModifiersState::SUPER);
            assert!(app.goto.is_some(), "Cmd+G is an explicit binding in each preset");
            stop(app);
        }
    }
    #[test]
    fn actual_host_rejects_delayed_navigation_after_cursor_or_document_change() {
        let (mut app, rx) = host(DOCUMENT);
        app.start_search();
        ctrl(&mut app, "f");
        text(&mut app, "needle");
        finish(&mut app, &rx);
        named(&mut app, NamedKey::Enter, false);
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(10)], 0).unwrap();
        finish(&mut app, &rx);
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 10);
        assert!(app.view.notice().contains("cancelled"));
        named(&mut app, NamedKey::F3, false);
        app.view.file_command("file.new").unwrap();
        app.apply(Damage::default());
        finish(&mut app, &rx);
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 0, "old tab hit must not navigate the new tab");
        query(&mut app, "absent");
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (0, true));
        stop(app);
    }
    #[test]
    fn actual_host_ime_field_fence_save_prompt_priority_and_replacement_refusal() {
        let (mut app, rx) = host(DOCUMENT);
        app.start_search();
        ctrl(&mut app, "f");
        text(&mut app, "needle");
        finish(&mut app, &rx);
        let destination = app.capture_search_composition().unwrap();
        named(&mut app, NamedKey::ArrowLeft, false);
        app.search_commit(destination, "BAD");
        assert_eq!(app.search_panel.text(SearchField::Query).0, "needle");
        assert!(app.view.notice().contains("cancelled"));
        named(&mut app, NamedKey::Escape, false);
        app.view.file_command("file.saveAs").unwrap();
        app.sync_file_ui();
        ctrl(&mut app, "f");
        assert!(!app.search_panel.is_open());
        assert!(matches!(app.capture_input_destination(), ime::Destination::Prompt { .. }));
        named(&mut app, NamedKey::Escape, false);
        ctrl(&mut app, "h");
        assert_eq!(app.search_panel.mode(), SearchMode::Replace);
        finish(&mut app, &rx);
        let revision = app.view.editor().unwrap().document().revision();
        press(&mut app, Key::Named(NamedKey::Enter), None, ModifiersState::CONTROL | ModifiersState::SHIFT);
        finish(&mut app, &rx);
        assert_eq!(app.view.editor().unwrap().document().revision(), revision);
        assert!(app.search_panel.status().contains("not admitted"));
        assert!(!app.view.document_busy(app.view.active_id()));
        stop(app);
    }

    #[test]
    fn polish_folder_replacement_counts_agree_in_preview_rows_and_completion() {
        let (mut app, rx, root) = worker_host("retain editor");
        let tree = root.join("singular-folder-replace");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("one.txt");
        std::fs::write(&path, b"needle").unwrap();
        app.set_search_root(tree);
        app.dispatch_search("search.replaceInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        app.search_input(SearchInput::Focus(SearchField::Replacement));
        app.search_input(SearchInput::Text("replacement"));
        app.search_input(SearchInput::ReplaceNext);
        finish(&mut app, &rx);
        let preview = app.search_panel.status().to_owned();
        let row = app.search_panel.results()[0].label.clone();
        let kwil_view_model::search_session::FileEvent::Hit(hit) = &app.search.as_ref().unwrap().state().files[0]
        else {
            panic!("preview row")
        };
        let summary = hit.line.clone();
        app.search_input(SearchInput::ReplaceAll);
        finish(&mut app, &rx);
        let completed = app.search_panel.status().to_owned();
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
        worker_stop(app, rx, root);
        assert!(preview.starts_with("Preview: 1 file, 1 match."), "{preview}");
        assert!(row.ends_with("1 match"), "{row}");
        assert_eq!(summary, b"1 match");
        assert!(completed.starts_with("Replacement complete: 1 file applied,"), "{completed}");
    }

    #[test]
    fn actual_host_folder_replace_preview_exclude_apply() {
        let (mut app, rx, root) = worker_host("retain editor");
        let tree = root.join("folder-replace");
        std::fs::create_dir(&tree).unwrap();
        let a = tree.join("a.txt");
        let b = tree.join("b.txt");
        std::fs::write(&a, b"x12\r\nx34\n").unwrap();
        std::fs::write(&b, b"x56\n").unwrap();
        app.set_search_root(tree);
        app.settings.search.regex = true;
        app.dispatch_search("search.replaceInFiles");
        folder_query(&mut app, "x([0-9]+)");
        finish(&mut app, &rx);
        app.search_input(SearchInput::Focus(SearchField::Replacement));
        app.search_input(SearchInput::SelectAll);
        app.search_input(SearchInput::Text("y${1}$$"));
        app.search_input(SearchInput::ReplaceNext);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.count(), (3, true));
        assert!(app.search_panel.folder_preview());
        let included = app.search_panel.results().iter().position(|r| r.label.contains("a.txt")).unwrap();
        // Select the file without toggling its inclusion.
        for _ in 0..included {
            app.search_input(SearchInput::RowNext);
        }
        press(&mut app, Key::Named(NamedKey::Enter), None, ModifiersState::ALT);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.results().len(), 2, "actual host opens individual match preview");
        // The painted checkbox row toggles through the same click path.
        click_row(&mut app, 1);
        assert_eq!(app.search_panel.results()[1].included, Some(false));
        press(&mut app, Key::Named(NamedKey::Enter), None, ModifiersState::ALT);
        finish(&mut app, &rx);
        let excluded = app.search_panel.results().iter().position(|r| r.label.contains("b.txt")).unwrap();
        app.search_input(SearchInput::SelectRow(excluded));
        assert!(app.search_panel.results()[excluded].label.starts_with("[ ]"));
        assert_eq!(app.search_panel.results()[excluded].text(), "b.txt — 1 match");
        app.search_input(SearchInput::ReplaceAll);
        finish(&mut app, &rx);
        assert_eq!(std::fs::read(a).unwrap(), b"y12$\r\nx34\n");
        assert_eq!(std::fs::read(b).unwrap(), b"x56\n");
        assert_eq!(bytes(&app), b"retain editor");
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_replacement_all_worker_completion_and_one_undo_redo() {
        let original = b"one two one one";
        let (mut app, rx, root) = worker_host(std::str::from_utf8(original).unwrap());
        replace_query(&mut app, &rx, "one", "longer");
        let revision = app.view.editor().unwrap().document().revision();
        press(&mut app, Key::Named(NamedKey::Enter), None, ModifiersState::CONTROL | ModifiersState::SHIFT);
        until(&mut app, &rx, |app| app.view.document_busy(app.view.active_id()));
        assert!(app.view.editor().is_none(), "the actual editor is owned by the fixed worker");
        assert!(app.search_panel.status().contains("Replacing"));
        assert!(!app.search_panel.status().contains("complete"));
        assert!(!app.search_panel.can_replace());
        app.search_input(SearchInput::ReplaceAll);
        assert!(app.search_panel.status().contains("still running"));
        finish(&mut app, &rx);
        assert_eq!(bytes(&app), b"longer two longer longer");
        assert_ne!(app.view.editor().unwrap().document().revision(), revision);
        assert!(app.search_panel.status().contains("Replacement complete"));
        assert_eq!(app.search_panel.count(), (0, true));
        assert_eq!(app.search_panel.text(SearchField::Query).0, "one");
        assert_eq!(app.search_panel.text(SearchField::Replacement).0, "longer");
        until(&mut app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
        app.view.execute("edit.undo", &Default::default(), 1).unwrap();
        assert_eq!(bytes(&app), original, "the whole replacement is one transaction");
        until(&mut app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
        app.view.execute("edit.redo", &Default::default(), 1).unwrap();
        assert_eq!(bytes(&app), b"longer two longer longer");
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_replacement_regex_captures_dollars_and_menu_next() {
        let (mut app, rx, root) = worker_host("x1 x2 x3");
        app.settings.search.regex = true;
        replace_query(&mut app, &rx, "x([0-9])", "y${1}$$");
        // Menu commands share exactly the same dispatcher as the shortcuts.
        assert!(app.dispatch_search("search.replaceAll"));
        finish(&mut app, &rx);
        assert_eq!(bytes(&app), b"y1$ y2$ y3$");
        assert!(app.search_panel.status().contains("Replacement complete"));
        app.settings.search.regex = false;
        replace_query(&mut app, &rx, "y", "z");
        press(&mut app, Key::Named(NamedKey::Enter), None, ModifiersState::CONTROL);
        finish(&mut app, &rx);
        assert_eq!(bytes(&app).iter().filter(|byte| **byte == b'z').count(), 1);
        assert!(app.dispatch_search("search.replaceNext"));
        finish(&mut app, &rx);
        let result = bytes(&app);
        assert_eq!(result.iter().filter(|byte| **byte == b'z').count(), 2);
        assert_eq!(result.iter().filter(|byte| **byte == b'y').count(), 1);
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_replacement_completion_does_not_acknowledge_a_new_query() {
        let (mut app, rx, root) = worker_host("one one");
        replace_query(&mut app, &rx, "one", "x");
        app.dispatch_search("search.replaceAll");
        until(&mut app, &rx, |app| app.view.document_busy(app.view.active_id()));
        app.search_input(SearchInput::Focus(SearchField::Query));
        query(&mut app, "x");
        finish(&mut app, &rx);
        assert_eq!(bytes(&app), b"x x");
        assert_eq!(app.search_panel.text(SearchField::Query).0, "x");
        assert_eq!(app.search_panel.count(), (2, true));
        assert!(!app.search_panel.status().contains("Replacement complete"));
        assert!(app.dispatch_search("search.replaceInFiles"));
        assert_eq!(app.search_panel.field(), SearchField::Replacement);
        assert_eq!(bytes(&app), b"x x", "opening folder replacement never edits the active file");
        worker_stop(app, rx, root);
    }

    #[test]
    fn actual_host_replacement_invalid_empty_and_stale_actions_never_edit() {
        let (mut app, rx, root) = worker_host("one one");
        ctrl(&mut app, "h");
        app.search_input(SearchInput::ReplaceAll);
        assert!(app.search_panel.status().contains("query"));
        assert!(!app.search_panel.can_replace());
        app.settings.search.regex = true;
        replace_query(&mut app, &rx, "one", "x");
        app.search_input(SearchInput::Focus(SearchField::Query));
        query(&mut app, "[");
        finish(&mut app, &rx);
        assert!(!app.search_panel.can_replace());
        app.search_input(SearchInput::ReplaceAll);
        assert_eq!(bytes(&app), b"one one");

        for change_document in [false, true] {
            app.settings.search.regex = false;
            replace_query(&mut app, &rx, "one", "x");
            app.search_origin = Origin::capture(&app.view);
            app.search_panel.input(app.search.as_mut().unwrap(), &app.view, SearchInput::ReplaceAll).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let action = loop {
                match rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("bounded replacement recipe")
                {
                    UserEvent::SearchReady => {
                        let outcome = app.search_panel.worker_ready(app.search.as_mut().unwrap(), &app.view);
                        if let Some(action) = outcome.action {
                            break action;
                        }
                    }
                    event => dispatch(&mut app, event),
                }
            };
            assert!(matches!(action, kwil_view_model::search_session::SearchAction::Replace(_)));
            if change_document {
                app.view
                    .execute("edit.insert", &CommandArgs { text: Some("!".into()), ..Default::default() }, 1)
                    .unwrap();
            } else {
                app.search_input(SearchInput::Focus(SearchField::Query));
                query(&mut app, "absent");
            }
            let before = bytes(&app);
            app.search_action(action);
            assert_eq!(bytes(&app), before);
            assert!(!app.view.document_busy(app.view.active_id()));
            assert!(app.view.notice().contains("cancelled"));
            finish(&mut app, &rx);
        }
        worker_stop(app, rx, root);
    }

    #[test]
    fn find_supports_ctrl_a_and_ctrl_word_navigation_and_deletion_without_closing() {
        let (mut app, _rx) = host("alpha beta gamma");
        app.dispatch_search("search.find");
        text(&mut app, "one two_3 four");
        assert_eq!(app.search_panel.text(SearchField::Query), ("one two_3 four", 14));
        ctrl(&mut app, "a");
        assert!(app.search_panel.is_open(), "Ctrl+A must not close Find");
        named(&mut app, NamedKey::End, false);
        press(&mut app, Key::Named(NamedKey::ArrowLeft), None, ModifiersState::CONTROL);
        assert_eq!(app.search_panel.text(SearchField::Query).1, 10);
        press(&mut app, Key::Named(NamedKey::Backspace), None, ModifiersState::CONTROL);
        assert_eq!(app.search_panel.text(SearchField::Query), ("one four", 4));
        press(&mut app, Key::Named(NamedKey::Delete), None, ModifiersState::CONTROL);
        assert_eq!(app.search_panel.text(SearchField::Query), ("one ", 4));
        assert!(app.search_panel.is_open(), "word shortcuts stay inside Find");
    }

    #[test]
    fn clicking_outside_find_keeps_it_open_and_unfocuses_it() {
        let (mut app, _rx) = host("alpha beta");
        app.dispatch_search("search.find");
        let rect = app.search_rect().unwrap();
        app.search_area = Some(rect);
        app.search_view.paint_test_rows(&app.search_panel, None, rect);
        app.pointer = (10, app.body_area().y + 10);
        assert!(!app.search_mouse(), "click outside Find falls through to editor");
        assert!(app.search_panel.is_open(), "Find stays open when clicking editor");
        app.search_unfocus();
        assert!(!app.search_key(&HostKey { logical_key: Key::Character("z".into()), text: Some("z"), repeat: false }));
    }

    #[test]
    fn menus_open_above_find_and_return_the_keyboard_to_it() {
        let (mut app, _rx) = host("alpha beta");
        for command in ["search.find", "search.findInFiles"] {
            app.dispatch_search(command);
            press(&mut app, Key::Character("f".into()), None, ModifiersState::ALT);
            assert_eq!(app.menu.state.menu(), Some(0), "Alt+F reaches the menu bar from {command}");
            text(&mut app, "q");
            assert_eq!(app.search_panel.text(SearchField::Query).0, "", "the open menu owns the keyboard");
            while app.menu.state.is_open() {
                named(&mut app, NamedKey::Escape, false);
            }
            assert!(app.search_focused(), "Escape closed the menu, not the panel");
            text(&mut app, "al");
            assert_eq!(app.search_panel.text(SearchField::Query).0, "al");
            app.search_input(SearchInput::SelectAll);
            app.search_input(SearchInput::Backspace);
            app.search_input(SearchInput::Cancel);
        }
    }

    #[test]
    fn a_replacement_refused_with_a_closed_panel_reaches_the_status_bar() {
        let (mut app, rx) = host(&format!("ax\n{}\nax", "a".repeat(70_000)));
        app.settings.search.regex = true;
        app.start_search();
        app.dispatch_search("search.replace");
        text(&mut app, "a.*x");
        finish(&mut app, &rx);
        app.search_input(SearchInput::Cancel);
        app.dispatch_search("search.findNext");
        finish(&mut app, &rx);
        app.dispatch_search("search.replaceNext");
        finish(&mut app, &rx);
        assert!(app.view.notice().starts_with("Nothing was replaced"), "{}", app.view.notice());
    }

    #[test]
    fn docked_panel_shares_the_body_with_the_text_at_every_size() {
        let (mut app, _rx) = host("alpha beta");
        for scale in [1.0, 1.25, 1.5, 2.0] {
            app.ui = chrome::Metrics::new(scale);
            for (w, h) in [(1440.0, 900.0), (800.0, 600.0), (640.0, 480.0), (480.0, 320.0), (320.0, 240.0)] {
                app.size = (app.ui.dip(w), app.ui.dip(h));
                app.search_input(SearchInput::Cancel);
                let whole = app.body_area();
                assert!(app.search_dock_area().is_none(), "a closed panel takes nothing");
                app.dispatch_search("search.replaceInFiles");
                let (text, dock) = (app.body_area(), app.search_dock_area().expect("room for the panel"));
                assert_eq!((text.x, text.y, text.width), (whole.x, whole.y, whole.width));
                assert_eq!(text.height + dock.h, whole.height, "text and panel share the body without a gap");
                assert_eq!(dock.y, text.y + text.height);
                assert!(dock.h <= whole.height * 3 / 4, "{w}x{h} at {scale}: {dock:?}");
                assert!(w < 800.0 || dock.h <= whole.height / 2 + 1, "a normal window keeps half for the text");
                assert!(text.height > app.ui.bar + app.ui.dip(chrome::tok::TEXT), "text stays visible at {w}x{h}");
            }
        }
        app.size = (app.ui.dip(300.0), app.ui.dip(110.0));
        assert!(app.search_dock_area().is_none(), "no room: the text keeps the window");
    }

    #[test]
    fn docked_panel_height_follows_the_drag_inside_its_bounds() {
        let (mut app, _rx) = host("alpha beta");
        app.dispatch_search("search.findInFiles");
        let start = app.search_dock_area().unwrap();
        app.search_view.dock.drag = Some(2);
        let drag = |app: &mut App, y: usize| {
            app.pointer = (50, y);
            assert!(app.search_dock_drag());
            app.search_dock_area().unwrap()
        };
        assert_eq!(drag(&mut app, start.y + 2 - 40).h, start.h + 40, "the edge stays under the pointer");
        let tallest = drag(&mut app, 0);
        assert!(app.body_area().height >= app.ui.bar + 3 * app.ui.dip(chrome::tok::TEXT), "text lines stay visible");
        assert!(tallest.h > start.h + 40);
        let bottom = app.size.1;
        let lowest = drag(&mut app, bottom);
        assert!(lowest.h < start.h && lowest.h > app.ui.dip(100.0), "fields and two rows stay visible");
        assert!(app.search_dock_release() && !app.search_dock_drag());
        // The height belongs to the user, in DIPs, and a smaller window limits it.
        app.search_view.dock.height = Some(400.0);
        app.size.1 = 360;
        assert!(app.search_dock_area().unwrap().h < 250);
        app.size.1 = 900;
        assert_eq!(app.search_dock_area().unwrap().h, 400);
    }

    #[test]
    fn docked_text_keeps_its_keys_and_other_surfaces_do_not_close_the_results() {
        let (mut app, _rx) = host("alpha beta");
        app.dispatch_search("search.findInFiles");
        app.search_unfocus();
        text(&mut app, "z");
        assert_eq!(app.search_panel.text(SearchField::Query).0, "");
        assert!(bytes(&app).starts_with(b"alpha beta") && bytes(&app).len() == 11, "typing edits the text");
        app.dispatch_search("search.findInFiles");
        ctrl(&mut app, "g");
        assert!(app.goto.is_some() && app.search_panel.is_open(), "Go to line leaves the docked panel alone");
        named(&mut app, NamedKey::Escape, false);
        assert!(!app.search_covers_text(), "the panel never blocks scrolling by copy");
        app.dispatch_search("search.findInFiles");
        named(&mut app, NamedKey::Escape, false);
        assert!(!app.search_panel.is_open(), "Escape closes the focused panel");
        named(&mut app, NamedKey::F4, false);
        assert!(app.view.notice().contains("Find in Files"), "F4 without results says what to do");
    }

    /// A replacement preview of `needle` over the given files.
    fn previewed(files: &[(&str, &str)]) -> (App, Receiver<UserEvent>, std::path::PathBuf, std::path::PathBuf) {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        for (name, text) in files {
            std::fs::write(folder.join(name), text).unwrap();
        }
        app.set_search_root(folder.clone());
        app.dispatch_search("search.replaceInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        app.search_input(SearchInput::Focus(SearchField::Replacement));
        app.search_input(SearchInput::Text("DONE"));
        app.search_input(SearchInput::ReplaceNext);
        finish(&mut app, &rx);
        assert!(app.search_panel.folder_preview());
        (app, rx, root, folder)
    }

    #[test]
    fn f4_in_a_replacement_preview_selects_and_opens_nothing() {
        let files = [("a.txt", "needle\n"), ("b.txt", "one\nneedle\nneedle\n"), ("c.txt", "needle\n")];
        let (mut app, rx, root, folder) = previewed(&files);
        let (tabs, active) = (tabs::ids(&app.view), app.view.active_id());
        named(&mut app, NamedKey::F4, false);
        assert_eq!(app.search_panel.selected(), 1, "the next row is selected");
        finish(&mut app, &rx);
        assert_eq!((tabs::ids(&app.view), app.view.active_id()), (tabs, active), "a preview row names no line");
        app.search_input(SearchInput::ReplaceAll);
        finish(&mut app, &rx);
        assert!(app.search_panel.status().contains("3 files applied, 0 skipped"), "{}", app.search_panel.status());
        assert_eq!(std::fs::read_to_string(folder.join("b.txt")).unwrap(), "one\nDONE\nDONE\n");
        worker_stop(app, rx, root);
    }

    #[test]
    fn files_skipped_by_a_replacement_are_listed_with_the_reason() {
        let files = [("a.txt", "needle\n"), ("b.txt", "needle\n"), ("c.txt", "needle\n")];
        let (mut app, rx, root, folder) = previewed(&files);
        std::fs::write(folder.join("b.txt"), "needle changed outside\n").unwrap();
        app.search_input(SearchInput::ReplaceAll);
        finish(&mut app, &rx);
        let status = app.search_panel.status().to_owned();
        assert!(status.contains("2 files applied, 1 skipped") && !status.contains("b.txt"), "{status}");
        let rows: Vec<_> = app.search_panel.results().iter().map(|row| row.label.clone()).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].starts_with("Skipped b.txt: ") && rows[0].contains("changed since preview"), "{rows:?}");
        // The next search shows results again.
        app.search_input(SearchInput::ToggleCase);
        finish(&mut app, &rx);
        assert!(results(&app).row_count() > 0);
        worker_stop(app, rx, root);
    }

    /// Change between text and bytes. The document worker refuses that while
    /// it still has other work, such as recovery data to write.
    fn switch_hex(app: &mut App, rx: &Receiver<UserEvent>, bytes: bool) {
        let busy = |app: &App| app.view.document_busy(app.view.active_id());
        until(app, rx, |app| {
            let status = app.document.live.transport.as_ref().unwrap().status();
            !status.occupied && !status.retry_pending && !busy(app) && app.view.recovery_notice().is_none()
        });
        assert!(app.dispatch_hex("view.toggleHex"));
        assert!(app.view.hex_active() == bytes || busy(app), "refused: {}", app.view.notice());
        until(app, rx, |app| app.view.hex_active() == bytes && !busy(app));
    }

    #[test]
    fn a_replacement_goes_on_while_the_active_tab_shows_bytes() {
        let files = [("a.txt", "needle\n"), ("b.txt", "needle\n"), ("c.txt", "needle\n"), ("other.txt", "text\n")];
        let (mut app, rx, root, folder) = previewed(&files);
        let other = folder.join("other.txt");
        app.view.open_path(other.clone()).unwrap();
        until(&mut app, &rx, |app| opened(app, &other));
        switch_hex(&mut app, &rx, true);
        assert!(app.search_panel.folder_preview(), "the docked preview stays");
        app.search_input(SearchInput::ReplaceAll);
        finish(&mut app, &rx);
        assert!(app.view.hex_active());
        assert!(app.search_panel.status().contains("3 files applied"), "{}", app.search_panel.status());
        assert_eq!(std::fs::read_to_string(folder.join("c.txt")).unwrap(), "DONE\n");
        switch_hex(&mut app, &rx, false);
        worker_stop(app, rx, root);
    }

    #[test]
    fn replacing_many_files_repaints_the_panel_a_few_times_a_second() {
        let names: Vec<_> = (0..40).map(|n| format!("f{n:02}.txt")).collect();
        let files: Vec<_> = names.iter().map(|name| (name.as_str(), "needle\n")).collect();
        let (mut app, rx, root, _) = previewed(&files);
        app.search_dirty = false;
        let start = Instant::now();
        app.search_input(SearchInput::ReplaceAll);
        let mut paints = 0;
        while app.search_panel.is_pending() {
            dispatch(&mut app, rx.recv_timeout(Duration::from_secs(10)).expect("progress"));
            paints += u32::from(std::mem::take(&mut app.search_dirty));
        }
        let quarters = (start.elapsed().as_millis() / 250) as u32;
        assert!(paints <= quarters + 3, "{paints} repaints in {quarters} quarters of a second");
        assert!(app.search_panel.status().contains("40 files applied"), "{}", app.search_panel.status());
        assert!(paints > 0, "the end is painted");
        worker_stop(app, rx, root);
    }

    #[test]
    fn results_in_files_with_other_encodings_are_found_again_too() {
        let text = "needle one\nplain\ncaf\u{e9} needle two\n";
        let marked = [&b"\xef\xbb\xbf"[..], text.as_bytes()].concat();
        let latin: Vec<u8> = text.chars().map(|c| u8::try_from(u32::from(c)).unwrap()).collect();
        for (kind, content) in [("byte order mark", marked), ("Latin-1", latin)] {
            let (mut app, rx, root) = worker_host("");
            let folder = folder_tree(&root);
            let path = folder.join("a.txt");
            std::fs::write(&path, content).unwrap();
            app.set_search_root(folder);
            app.dispatch_search("search.findInFiles");
            folder_query(&mut app, "needle");
            finish(&mut app, &rx);
            named(&mut app, NamedKey::F4, false);
            until(&mut app, &rx, |app| opened(app, &path));
            named(&mut app, NamedKey::F4, false);
            named(&mut app, NamedKey::F4, true);
            assert_eq!((app.view.notice(), app.view.editor().unwrap().primary_cursor().head), ("", 0), "{kind}");
            app.search_unfocus();
            let args = CommandArgs { text: Some("new\nnew\n".into()), ..Default::default() };
            app.view.execute("edit.insert", &args, 1).unwrap();
            app.view.sync_all();
            until(&mut app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
            for (shift, at) in [(false, "new\nnew\nneedle one\nplain\n".len()), (true, "new\nnew\n".len())] {
                named(&mut app, NamedKey::F4, shift);
                assert_eq!(app.view.editor().unwrap().primary_cursor().head, at as u64, "{kind}");
                assert_eq!(app.view.notice(), "", "{kind}");
            }
            app.view.file_command("file.save").unwrap();
            until(&mut app, &rx, |app| !app.view.editor().unwrap().document().is_dirty());
            worker_stop(app, rx, root);
        }
    }

    #[test]
    fn another_search_folder_during_the_last_file_keeps_what_the_replacement_says() {
        let files = [("a.txt", "needle\n"), ("b.txt", "needle\n"), ("c.txt", "needle\n")];
        let (mut app, rx, root, folder) = previewed(&files);
        std::fs::write(folder.join("a.txt"), "needle changed outside\n").unwrap();
        app.search_input(SearchInput::ReplaceAll);
        until(&mut app, &rx, |app| app.search_panel.status().contains("file 3 of 3"));
        app.set_search_root(root.clone());
        finish(&mut app, &rx);
        app.search_ready();
        assert!(!app.search_panel.is_pending(), "no search of its own starts");
        let status = app.search_panel.status();
        assert!(status.contains("Replacement complete: 2 files applied, 1 skipped"), "{status}");
        assert!(app.search_panel.results()[0].label.starts_with("Skipped a.txt: "));
        // The next search is one in the new folder.
        app.search_input(SearchInput::ToggleCase);
        finish(&mut app, &rx);
        assert_eq!(app.search_panel.text(SearchField::Root).0, root.to_string_lossy());
        assert!(results(&app).row_count() > 0);
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_result_is_opened_at_its_line_after_an_edit_above_it() {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        let path = folder.join("a.txt");
        std::fs::write(&path, "one\nneedle first\nthree\nneedle second\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        named(&mut app, NamedKey::F4, false);
        until(&mut app, &rx, |app| opened(app, &path));
        let insert = |app: &mut App, at: u64, text: &str| {
            app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(at)], 0).unwrap();
            let args = CommandArgs { text: Some(text.into()), ..Default::default() };
            app.view.execute("edit.insert", &args, 1).unwrap();
            app.view.sync_all();
            until(app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
        };
        app.search_unfocus();
        insert(&mut app, 0, "new 1\nnew 2\n");
        named(&mut app, NamedKey::F4, false);
        let at = "new 1\nnew 2\none\nneedle first\nthree\n".len() as u64;
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, at, "the line that says needle second");
        assert_eq!(app.view.notice(), "");
        app.view.compare.open = true;
        let row = row_of(&app, "Line 2: needle first");
        click_row(&mut app, row);
        assert!(!app.view.compare.open, "an opened result is not hidden by the comparison");
        app.search_unfocus();
        insert(&mut app, at, "no ");
        named(&mut app, NamedKey::F4, false);
        assert_eq!(app.view.notice(), LINE_IS_GONE, "a changed line is not passed off as the result");
        app.view.file_command("file.save").unwrap();
        until(&mut app, &rx, |app| !app.view.editor().unwrap().document().is_dirty());
        worker_stop(app, rx, root);
    }

    #[test]
    fn rows_painted_before_the_final_order_take_no_click() {
        let (mut app, rx, root) = worker_host("");
        let folder = folder_tree(&root);
        std::fs::write(folder.join("a.txt"), "needle\n").unwrap();
        app.set_search_root(folder);
        app.dispatch_search("search.findInFiles");
        folder_query(&mut app, "needle");
        finish(&mut app, &rx);
        let rect = paint_folder(&mut app);
        let painted = app.search_view.fence;
        assert!(painted.1, "the complete list is in its final order");
        app.search_view.fence = (painted.0, false);
        app.pointer = (rect.x, rect.y);
        let collapsed = |app: &App| results(app).files()[0].collapsed;
        assert!(app.search_mouse() && !collapsed(&app), "the row may have been another file");
        app.search_view.fence = painted;
        app.search_view.epoch = app.search_panel.epoch();
        assert!(app.search_mouse() && collapsed(&app));
        worker_stop(app, rx, root);
    }

    #[test]
    fn the_edit_menu_acts_on_what_has_the_keyboard() {
        let (mut app, rx) = host("alpha beta alpha");
        app.start_search();
        ctrl(&mut app, "f");
        text(&mut app, "alpha");
        finish(&mut app, &rx);
        let selection = |app: &App| app.view.editor().unwrap().primary_cursor().selection();
        let before = selection(&app);
        app.run_menu_command(None, "edit.selectAll");
        assert_eq!(selection(&app), before, "the document is not selected behind the field");
        text(&mut app, "b");
        assert_eq!(app.search_panel.text(SearchField::Query).0, "b", "the field was");
        // A command the field does not know belongs to the text, keyboard included.
        app.run_menu_command(None, "edit.duplicateLine");
        assert!(!app.search_focused());
        assert_eq!(bytes(&app), b"alpha beta alpha\nalpha beta alpha");
        finish(&mut app, &rx);
        stop(app);
    }

    #[test]
    fn boxes_in_the_results_repaint_when_the_wide_font_arrives() {
        let (mut app, _rx) = host("");
        app.search_dirty = false;
        app.chrome_font_changed();
        assert!(!app.search_dirty, "nothing to repaint while the panel is closed");
        app.dispatch_search("search.findInFiles");
        app.search_dirty = false;
        app.chrome_font_changed();
        assert!(app.search_dirty && app.chrome_dirty);
    }

    #[test]
    fn find_card_counts_positions_and_leaves_the_status_bar_alone() {
        let (mut app, rx) = host("needle one\nneedle two\nneedle three\n");
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.start_search();
        ctrl(&mut app, "f");
        text(&mut app, "needle");
        finish(&mut app, &rx);
        let label = |app: &App| app.search_panel.counter(&app.view).label();
        assert_eq!((label(&app).as_str(), app.view.notice()), ("3 matches", ""));
        named(&mut app, NamedKey::Enter, false);
        finish(&mut app, &rx);
        assert_eq!((label(&app).as_str(), app.view.notice()), ("1 of 3", ""));
        named(&mut app, NamedKey::Enter, true);
        finish(&mut app, &rx);
        assert_eq!(label(&app), "3 of 3");
        assert!(app.search_panel.match_selected(&app.view), "the row painter frames this match");
        named(&mut app, NamedKey::Escape, false);
        // With the card closed, F3 reports in the status bar instead.
        named(&mut app, NamedKey::F3, false);
        finish(&mut app, &rx);
        assert_eq!(app.view.notice(), "1 of 3");
    }
}
