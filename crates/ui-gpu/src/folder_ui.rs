//! The folder list at the left of the text: a visual and input adapter over
//! the shared `FolderList`. It exists only while a folder is open, so a single
//! file keeps the whole window. With vertical tabs it shares their column.
use super::*;
use crate::canvas::Canvas;
use chrome::Metrics;
use desktop::{Colors, RowLook, RowState, Sizes};
use kwil_core_commands::settings::TabLayout;
use kwil_view_model::TabArea;
use kwil_view_model::folder_list::{FolderList, Outcome, Row, RowKind};
use std::path::PathBuf;

const MIN_DIP: f64 = 120.0;
/// Rows of the list that vertical tabs always leave visible, header included.
const MIN_ROWS: usize = 4;
const SHOW_LIST: &str = "folder.show_list";
const NOT_FOR_THE_TEXT: &str = "The folder list has the keyboard. Press Tab to go to the text";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Row(usize),
    /// The right edge: drag it to change the width.
    Edge,
}

pub(super) struct Host {
    pub list: FolderList,
    /// The list has the keyboard.
    pub focused: bool,
    pub dirty: bool,
    /// Width in DIPs the user dragged the list to.
    pub width: Option<f64>,
    /// Distance of the pointer from the right edge while dragging.
    pub drag: Option<usize>,
    pub hover: Option<Target>,
    /// Rectangle of the last frame; another one repaints the whole window.
    pub painted: Option<Rect>,
    /// The user wants to see the list although the setting still hides it.
    reveal: bool,
    /// The key that gave the keyboard to the text. Until it is released, its
    /// repetitions would edit the text.
    leaving: Option<Key>,
    /// The tab that was active at the last sync.
    active: Option<kwil_view_model::SessionDocumentId>,
    current: Option<PathBuf>,
    scroll: usize,
    visible: usize,
    revealed: Option<usize>,
}

impl Host {
    pub fn new(proxy: &HostProxy) -> Self {
        let proxy = proxy.clone();
        Self {
            list: FolderList::new(move || {
                let _ = proxy.send_event(UserEvent::FolderReady);
            }),
            focused: false,
            dirty: false,
            width: None,
            drag: None,
            hover: None,
            painted: None,
            reveal: false,
            leaving: None,
            active: None,
            current: None,
            scroll: 0,
            visible: 1,
            revealed: None,
        }
    }
}

/// What a command acts on while the list may have the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// The window or whole files: it runs, and the keyboard stays.
    Window,
    /// Something that opens in place of the text and takes the keyboard.
    Body,
    /// The text at the caret.
    Text,
}
fn scope(id: &str) -> Scope {
    match id.split_once('.').map_or(id, |(group, _)| group) {
        // Find is a prompt of its own in the hex view.
        _ if matches!(id, "navigation.goToLine" | "search.find" | "view.logFilters") => Scope::Body,
        "compare" | "log" => Scope::Body,
        _ if matches!(id, "search.replaceAll" | "search.replaceNext") => Scope::Text,
        "commandLine" | "file" | "search" | "settings" | "theme" | "update" | "view" => Scope::Window,
        // Also every command that is added later, until it is listed here.
        _ => Scope::Text,
    }
}

fn row_height(s: &Sizes) -> usize {
    s.text + s.xs
}
fn header_height(s: &Sizes) -> usize {
    s.text + 2 * s.sm
}

/// Takes the list's region off the window layout and returns it. Horizontal
/// tabs keep their full row; vertical tabs keep the top of the shared column
/// and give the rest to the list, at least half once there are many tabs.
pub(super) fn split(
    layout: &mut chrome::Layout,
    kind: TabLayout,
    tabs: usize,
    width: Option<f64>,
    m: &Metrics,
) -> Option<Rect> {
    let s = Sizes::new(m);
    let window = layout.title.width;
    let content = layout.body.height;
    if content < header_height(&s) + MIN_ROWS * row_height(&s) {
        return None;
    }
    let width = width.map_or(m.side, |dip| m.dip(dip)).min(window / 3).max(m.dip(MIN_DIP).min(window / 2));
    layout.body.x = width;
    layout.body.width = window.saturating_sub(width);
    let mut area = Rect { x: 0, y: layout.body.y, w: width, h: content };
    if kind == TabLayout::Vertical {
        // The + button has a row of its own.
        let wanted = (tabs.max(1) + 1).saturating_mul(m.row);
        let list = (content / 2).max(header_height(&s) + MIN_ROWS * row_height(&s));
        let strip = wanted.min(content.saturating_sub(list));
        layout.strip = TabArea { width, height: strip, ..layout.strip };
        area.y += strip;
        area.h -= strip;
    }
    Some(area)
}

/// Rectangle of one visible row.
fn row_rect(area: Rect, index: usize, m: &Metrics) -> Rect {
    let s = Sizes::new(m);
    let height = row_height(&s);
    Rect {
        x: area.x + s.xs,
        y: area.y + header_height(&s) + index * height,
        w: area.w.saturating_sub(2 * s.xs),
        h: height,
    }
}
fn visible_rows(area: Rect, m: &Metrics) -> usize {
    let s = Sizes::new(m);
    (area.h.saturating_sub(header_height(&s) + s.xs) / row_height(&s)).max(1)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    host: &mut Host,
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    theme: &kwil_core_commands::theme::Theme,
    m: &Metrics,
    area: Rect,
    below_tabs: bool,
) {
    let (c, s) = (Colors::new(theme), Sizes::new(m));
    Canvas::new(pixels, stride).fill(area, c.sidebar);
    let grip = host.drag.is_some() || host.hover == Some(Target::Edge);
    let (thick, color) = if grip { (s.focus, c.accent) } else { (s.hairline, c.border) };
    Canvas::new(pixels, stride).fill(Rect { x: (area.x + area.w).saturating_sub(thick), w: thick, ..area }, color);
    if below_tabs {
        // A line between the two lists of the shared column.
        Canvas::new(pixels, stride).fill(Rect { h: s.hairline, ..area }, c.border);
    }
    let title = Rect { x: area.x + s.md, y: area.y + s.sm, w: area.w.saturating_sub(2 * s.md), h: s.text };
    desktop::label(pixels, stride, font, title, &host.list.title(), c.fg);
    let total = host.list.rows().len();
    host.visible = visible_rows(area, m);
    let selected = host.list.selected();
    if host.revealed != Some(selected) {
        host.revealed = Some(selected);
        host.scroll = desktop::reveal(host.scroll, selected, host.visible, total);
    }
    host.scroll = host.scroll.min(total.saturating_sub(host.visible));
    let look = RowLook::on(&c, c.sidebar, s.radius);
    let font = font.small();
    for (offset, row) in host.list.rows().iter().enumerate().skip(host.scroll).take(host.visible) {
        let rect = row_rect(area, offset - host.scroll, m);
        // The open file has the selection colour; the bar marks the keyboard.
        let current = row.kind == RowKind::File && host.current.as_deref() == Some(row.path.as_path());
        let cursor = host.focused && offset == selected;
        let hovered = host.hover == Some(Target::Row(offset)) || cursor;
        desktop::row_fill(pixels, stride, rect, RowState::new(current, hovered), &look);
        if cursor {
            desktop::row_indicator(pixels, stride, rect, &look, &s);
        }
        let x = rect.x + s.xs + row.depth * s.md;
        let folder = if let RowKind::Folder { open } = row.kind { Some(open) } else { None };
        if let Some(open) = folder {
            let icon = if open { icons::Icon::Down } else { icons::Icon::Forward };
            let center = (x as f32 + s.sm as f32, rect.y as f32 + rect.h as f32 / 2.0);
            icons::draw(pixels, stride, icon, center, s.md, c.muted);
        }
        let x = x + s.lg + s.xxs;
        let clip = Rect { x, w: (rect.x + rect.w).saturating_sub(x + s.xs), ..rect };
        desktop::label(pixels, stride, font, clip, &label(row), text_color(&row.kind, current, &c));
    }
    let track = Rect {
        y: area.y + header_height(&s),
        h: host.visible * row_height(&s),
        w: area.w.saturating_sub(s.xs),
        ..area
    };
    desktop::scroll_thumb(pixels, stride, track, host.scroll, host.visible, total, &c, &s);
    host.dirty = false;
    host.painted = Some(area);
}

/// What a row says, on the screen and to a screen reader.
pub(super) fn label(row: &Row) -> std::borrow::Cow<'_, str> {
    match row.kind {
        RowKind::Note(note) => note.into(),
        RowKind::LinkedFolder => format!("{} (link)", row.name).into(),
        RowKind::Folder { .. } | RowKind::File | RowKind::More => row.name.as_str().into(),
    }
}
fn text_color(kind: &RowKind, current: bool, c: &Colors) -> u32 {
    match kind {
        RowKind::Folder { .. } | RowKind::LinkedFolder => c.fg,
        RowKind::File if current => c.fg,
        RowKind::File | RowKind::Note(_) => c.muted,
        RowKind::More => c.accent,
    }
}

impl App {
    fn folder_wanted(&self) -> bool {
        self.settings.folder.show_list || self.folder.reveal
    }
    pub(super) fn folder_shown(&self) -> bool {
        self.folder_wanted() && self.folder.list.root().is_some()
    }
    /// Take the list's region off `layout`, if the list is shown and fits.
    pub(super) fn folder_split(&self, layout: &mut chrome::Layout) -> Option<Rect> {
        if !self.folder_shown() {
            return None;
        }
        let tabs = self.view.session().tabs().len();
        split(layout, self.settings.tabs.layout, tabs, self.folder.width, &self.ui)
    }
    fn folder_target(&self, pointer: (usize, usize)) -> Option<Target> {
        if self.surface_at(pointer) != Layer::Folder {
            return None;
        }
        let area = self.folder.painted?;
        let s = Sizes::new(&self.ui);
        if pointer.0 + s.xs >= area.x + area.w {
            return Some(Target::Edge);
        }
        (0..self.folder.visible)
            .find(|index| row_rect(area, *index, &self.ui).contains(pointer))
            .map(|index| Target::Row(self.folder.scroll + index))
            .filter(|target| matches!(target, Target::Row(row) if *row < self.folder.list.rows().len()))
    }
    pub(super) fn folder_contains(&self, pointer: (usize, usize)) -> bool {
        self.folder.painted.is_some_and(|area| area.contains(pointer))
    }
    fn folder_redraw(&mut self) {
        self.folder.dirty = self.folder_shown() || self.folder.painted.is_some();
        self.accessibility_dirty = true;
        self.request_frame();
    }
    /// Bring the list in line with the session, which knows the open folder,
    /// with the active file and with the settings. Reads nothing itself.
    pub(super) fn folder_sync(&mut self) {
        let shown = self.folder_shown();
        self.folder.reveal |= self.view.take_folder_opened();
        if self.folder.reveal {
            if self.settings_loaded && self.settings.folder.show_list {
                self.folder.reveal = false;
            } else if let Some(panel) = &mut self.settings_panel {
                // Refused while another setting is edited; the next sync tries again.
                let _ = panel.switch(SHOW_LIST, Some(true));
            }
        }
        self.folder.list.set_shown(self.folder_wanted());
        if self.folder_shown() != shown {
            self.folder_redraw();
        }
        let wanted = self.view.open_folder_state();
        if wanted.map(|folder| folder.root.as_path()) != self.folder.list.root() {
            match wanted.cloned() {
                Some(folder) => {
                    if let Err(error) = self.folder.list.open(folder.root, &folder.expanded) {
                        self.view.set_notice(format!("The folder list is unavailable: {error}"));
                    }
                }
                None => {
                    self.folder.list.close();
                    self.folder.focused = false;
                }
            }
            self.folder.scroll = 0;
            self.folder_redraw();
        }
        if self.view.take_folder_outdated() {
            self.folder.list.refresh();
        }
        // Whatever opened or chose another tab: typing belongs to it now.
        let active = self.view.active_id();
        if self.folder.active.replace(active) != Some(active) {
            self.folder_focus(false);
        }
        let current = self.view.tab_path(active);
        if self.folder.current != current {
            if let Some(path) = &current {
                self.folder.list.saved(path);
            }
            self.folder.current = current;
            if self.folder_shown() {
                self.folder_redraw();
            }
        }
    }
    pub(super) fn folder_ready(&mut self) {
        if self.folder.list.worker_ready() {
            self.folder_changed();
        }
    }
    fn folder_changed(&mut self) {
        self.view.set_expanded_folders(self.folder.list.expanded());
        self.folder_redraw();
    }
    pub(super) fn folder_focus(&mut self, focused: bool) {
        if self.folder.focused == focused {
            return;
        }
        self.folder.focused = focused;
        // A key sequence does not go on in another place.
        if let Some(keys) = &mut self.keys {
            keys.cancel_pending();
        }
        if focused {
            self.search_unfocus();
            self.folder.revealed = None;
        } else if self.view.notice() == NOT_FOR_THE_TEXT {
            let damage = self.view.set_notice(String::new());
            self.apply(damage);
        }
        self.folder_redraw();
        // The hex view closes its prompt when the keyboard goes elsewhere. Told
        // later, it would close one that opens now, and digits would be bytes.
        if self.view.hex_active() {
            self.apply(Damage::default());
        }
    }
    fn folder_activate(&mut self, row: usize) {
        match self.folder.list.activate(row) {
            Outcome::Open(path) => self.folder_open_file(path),
            outcome => self.folder_folded(outcome),
        }
    }
    fn folder_folded(&mut self, outcome: Outcome) {
        if let Outcome::Say(text) = outcome {
            let damage = self.view.set_notice(text);
            self.apply(damage);
        }
        self.folder_changed();
    }
    /// Asked before every command. While the list has the keyboard, a key never
    /// runs a command for the text; the same command from a menu or the palette
    /// is meant for the text, which gets the keyboard first.
    pub(super) fn folder_admits(&mut self, id: &str, by_key: bool) -> bool {
        let scope = scope(id);
        if scope == Scope::Text && by_key && self.folder_has_keys() {
            // Undo or paste that does nothing would look like a fault.
            if id.starts_with("edit.") {
                let damage = self.view.set_notice(NOT_FOR_THE_TEXT.into());
                self.apply(damage);
            }
            return false;
        }
        if scope != Scope::Window {
            self.folder_focus(false);
        }
        true
    }
    /// Open a listed file and go on in its text.
    fn folder_open_file(&mut self, path: PathBuf) {
        if let Err(error) = self.view.open_listed_file(path) {
            self.view.set_notice(format!("Open failed: {error}"));
        }
        // The comparison would cover the file.
        self.view.compare.close();
        self.folder_focus(false);
        self.sync_file_ui();
        self.apply(Damage { full: true, status: true, ..Default::default() });
    }
    /// Keys of the focused list. It takes all of them except shortcuts and
    /// function keys, which go on to the keymap (see `folder_admits`).
    pub(super) fn folder_key(&mut self, event: &HostKey<'_>) -> bool {
        if event.repeat && self.folder.leaving.as_ref() == Some(&event.logical_key) {
            return true;
        }
        self.folder.leaving = None;
        if !self.folder_has_keys() {
            return false;
        }
        // Shift+F10 asks for a menu, and the only one there is belongs to the text.
        let text_menu = self.mods.shift_key() && event.logical_key == Key::Named(NamedKey::F10);
        let shortcut = self.mods.control_key() || self.mods.super_key() || self.mods.alt_key();
        // The last key of Ctrl+K S is a letter.
        let sequence = matches!(event.logical_key, Key::Character(_))
            && self.keys.as_ref().is_some_and(kwil_core_commands::keymap::KeymapEngine::in_sequence);
        if shortcut || sequence || input::is_function_key(&event.logical_key) && !text_menu {
            return false;
        }
        // Any other key ends a sequence; one like Ctrl alone is part of the next.
        if input::chord(&event.logical_key, self.mods).is_some()
            && let Some(keys) = &mut self.keys
        {
            keys.cancel_pending();
        }
        let page = self.folder.visible as isize;
        match event.logical_key {
            Key::Named(NamedKey::ArrowDown) => self.folder.list.step(1),
            Key::Named(NamedKey::ArrowUp) => self.folder.list.step(-1),
            Key::Named(NamedKey::PageDown) => self.folder.list.step(page),
            Key::Named(NamedKey::PageUp) => self.folder.list.step(-page),
            Key::Named(NamedKey::Home) => self.folder.list.step(isize::MIN),
            Key::Named(NamedKey::End) => self.folder.list.step(isize::MAX),
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                let outcome = self.folder.list.fold(event.logical_key == Key::Named(NamedKey::ArrowRight));
                self.folder_folded(outcome);
            }
            Key::Named(NamedKey::Enter) if !event.repeat => {
                self.folder_activate(self.folder.list.selected());
                self.folder.leaving = Some(event.logical_key.clone());
            }
            Key::Named(NamedKey::Tab | NamedKey::Escape) => {
                self.folder_focus(false);
                self.folder.leaving = Some(event.logical_key.clone());
            }
            _ => {}
        }
        self.folder_redraw();
        true
    }
    /// The list has the keyboard, unless something above it took it. Then keys
    /// and composed text go nowhere else, whatever is shown beside the list.
    pub(super) fn folder_has_keys(&self) -> bool {
        self.folder.focused && self.folder.painted.is_some() && self.folder_shown() && !self.search_covered()
    }
    pub(super) fn folder_mouse(&mut self) -> bool {
        if self.surface_at(self.pointer) != Layer::Folder {
            self.folder_focus(false);
            return false;
        }
        match self.folder_target(self.pointer) {
            Some(Target::Row(row)) => self.folder_press(row),
            Some(Target::Edge) => {
                let area = self.folder.painted.expect("painted list");
                self.folder.drag = Some(area.x + area.w - self.pointer.0);
                self.folder_redraw();
            }
            None => self.folder_focus(true),
        }
        true
    }
    pub(super) fn folder_track(&mut self) {
        let hover = self.folder_target(self.pointer);
        if hover != self.folder.hover {
            self.folder.hover = hover;
            self.folder_redraw();
        }
    }
    pub(super) fn folder_wheel(&mut self, steps: i64) {
        let last = self.folder.list.rows().len().saturating_sub(self.folder.visible) as i64;
        self.folder.scroll = (self.folder.scroll as i64 + steps).clamp(0, last) as usize;
        self.folder.hover = self.folder_target(self.pointer);
        self.folder_redraw();
    }
    pub(super) fn folder_drag(&mut self) -> bool {
        let Some(grip) = self.folder.drag else { return false };
        self.folder.width = Some((self.pointer.0 + grip) as f64 / self.ui.scale);
        // Keep the width the window really gives it.
        let mut layout = chrome::layout(self.size, &self.ui, self.settings.tabs.layout);
        if let Some(area) = self.folder_split(&mut layout) {
            self.folder.width = Some(area.w as f64 / self.ui.scale);
        }
        self.folder_redraw();
        true
    }
    pub(super) fn folder_release(&mut self) -> bool {
        if self.folder.drag.take().is_none() {
            return false;
        }
        self.remember_placement();
        self.folder_redraw();
        true
    }
    pub(super) fn dispatch_folder(&mut self, command: &str) -> bool {
        if command != "view.toggleFolderList" {
            return false;
        }
        if self.folder.list.root().is_none() {
            let damage = self.view.set_notice("Open a folder first".into());
            self.apply(damage);
            return true;
        }
        // The list takes the keyboard when it appears and gives it back when it
        // goes. It appears at once; the setting arrives with the saved settings.
        let show = !self.folder_shown();
        self.folder.reveal = show;
        self.switch_setting(SHOW_LIST, Some(show));
        self.folder.list.set_shown(self.folder_wanted());
        self.folder_focus(show);
        self.folder_redraw();
        true
    }
    /// Rows for assistive technology: the painted ones, and the folders around
    /// the first of them, which tell how many entries their level has.
    pub(super) fn folder_rows(&self) -> impl Iterator<Item = (usize, &Row)> {
        let rows = self.folder.list.rows();
        let first = self.folder.scroll.min(rows.len());
        let around = std::iter::successors(rows.get(first).and_then(|row| row.parent), |row| rows[*row].parent);
        let mut wanted: Vec<_> = around.collect();
        wanted.reverse();
        wanted.extend((first..rows.len()).take(self.folder.visible));
        wanted.into_iter().map(|index| (index, &rows[index]))
    }
    /// Assistive technology moves the keyboard to a row without opening it.
    pub(super) fn folder_select(&mut self, row: usize) {
        self.folder.list.select(row);
        self.folder_focus(true);
        self.folder_redraw();
    }
    /// A click: a file opens and gets the keyboard, so that typing can go on at
    /// once; on a folder the keyboard stays in the list.
    pub(super) fn folder_press(&mut self, row: usize) {
        self.folder_focus(true);
        self.folder_activate(row);
    }
    /// The place of the list in this frame. Another one than in the last frame
    /// repaints the whole window; without one nothing of the list is waiting.
    pub(super) fn folder_frame(&mut self) -> Option<Rect> {
        let area = self.folder_area();
        if self.folder.painted != area {
            self.folder.painted = area;
            self.pending.full = true;
        }
        self.folder.dirty &= area.is_some();
        area
    }
}

#[cfg(test)]
impl App {
    pub(super) fn folder_wheel_for_test(&mut self, scroll: usize, visible: usize) {
        (self.folder.scroll, self.folder.visible) = (scroll, visible);
    }
}

/// The folder a list row stands for, in tests that click it.
#[cfg(test)]
fn row_of(host: &Host, path: &std::path::Path) -> usize {
    host.list.rows().iter().position(|row| row.path == path).expect("a listed path")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_ui::host_dispatch_tests::{named, press, text, until, worker_host, worker_stop};
    use std::path::Path;

    #[test]
    fn list_tabs_and_text_share_the_window_without_gaps_in_both_tab_layouts() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut m = Metrics::new(scale);
            // Window buttons in the title row, where vertical tabs put the menus.
            m.caption = chrome::Caption { client: true, lead: m.dip(38.0), button: m.dip(44.0) };
            let s = Sizes::new(&m);
            for (w, h) in [(1440.0, 900.0), (800.0, 600.0), (520.0, 420.0)] {
                let size = (m.dip(w), m.dip(h));
                for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
                    let whole = chrome::layout(size, &m, kind);
                    for (tabs, width) in [(1, None), (5, Some(10.0)), (60, Some(9000.0)), (60, None)] {
                        let mut layout = whole;
                        let area = split(&mut layout, kind, tabs, width, &m).expect("room for the list");
                        assert_eq!(area.x + area.w, layout.body.x);
                        assert_eq!(layout.body.x + layout.body.width, size.0);
                        assert_eq!(area.y + area.h, layout.status.y);
                        assert!(area.w <= size.0 / 3 || area.w == m.dip(MIN_DIP), "{w}: the text keeps the most room");
                        assert!(area.h >= header_height(&s) + MIN_ROWS * row_height(&s), "the list stays usable");
                        match kind {
                            TabLayout::Horizontal => {
                                assert_eq!((layout.strip, area.y), (whole.strip, whole.body.y), "tabs keep their row")
                            }
                            TabLayout::Vertical => {
                                assert_eq!(layout.strip.y + layout.strip.height, area.y, "one column, two parts");
                                assert_eq!(layout.strip.width, area.w);
                                assert!(layout.strip.height >= m.row.min(tabs * m.row));
                            }
                        }
                    }
                }
            }
            let mut layout = chrome::layout((m.dip(600.0), m.dip(190.0)), &m, TabLayout::Horizontal);
            let before = layout;
            assert!(split(&mut layout, TabLayout::Horizontal, 1, None, &m).is_none());
            assert_eq!(layout, before, "without room the text keeps the window");
        }
    }

    fn project(root: &Path) -> PathBuf {
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(project.join("b.txt"), "b\n").unwrap();
        project
    }
    /// Record the list's rectangle the way a frame does.
    fn paint(app: &mut App) -> Rect {
        let area = app.folder_area().expect("the list is shown");
        app.folder.painted = Some(area);
        app.folder.visible = visible_rows(area, &app.ui);
        area
    }
    fn click(app: &mut App, path: &Path) {
        let area = paint(app);
        let row = row_rect(area, row_of(&app.folder, path) - app.folder.scroll, &app.ui);
        app.pointer = (row.x + row.w / 2, row.y + row.h / 2);
        assert!(app.folder_mouse());
    }
    fn listed(app: &App, path: &Path) -> bool {
        app.folder.list.rows().iter().any(|row| row.path == path && !matches!(row.kind, RowKind::Note(_)))
    }
    fn active(app: &App) -> Option<PathBuf> {
        app.view.editor()?.document().path().map(Path::to_owned)
    }

    #[test]
    fn open_folder_shows_the_list_which_opens_files_and_closes_again() {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        let (source, b) = (project.join("src"), project.join("b.txt"));
        let a = source.join("a.rs");
        app.settings_loaded = true;
        let whole = app.layout();
        assert!(app.folder_area().is_none(), "one file looks like Notepad");
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &b));
        let area = paint(&mut app);
        assert_eq!((app.layout().body.x, app.body_area().x), (area.w, area.w), "the text moves right");
        assert_eq!(app.folder.list.title(), "project");
        // A click opens a folder, and the keyboard stays in the list.
        click(&mut app, &source);
        until(&mut app, &rx, |app| listed(app, &a));
        assert!(app.folder_has_keys());
        assert_eq!(
            app.view.open_folder_state().unwrap().expanded,
            std::slice::from_ref(&source),
            "remembered in the session"
        );
        // A click on a file opens it, and typing goes on in its text.
        click(&mut app, &b);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&b));
        assert!(!app.folder.focused);
        assert_eq!(app.folder.current.as_ref(), Some(&b), "the open file is the highlighted one");
        app.folder_focus(true);
        let revision = app.view.editor().unwrap().document().revision();
        text(&mut app, "x");
        press(&mut app, Key::Named(NamedKey::Backspace), None, ModifiersState::CONTROL);
        assert_eq!(app.view.editor().unwrap().document().revision(), revision, "letters do not reach the text");
        assert!(matches!(app.ime_capture(), ime::Destination::Cancelled), "neither do composed ones");
        // Up to src/a.rs, Enter opens it and continues in the text.
        named(&mut app, NamedKey::ArrowUp, false);
        named(&mut app, NamedKey::Enter, false);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&a));
        assert!(!app.folder.focused);
        app.folder_focus(true);
        named(&mut app, NamedKey::Escape, false);
        assert!(!app.folder.focused && app.folder_shown(), "Escape returns to the text");
        // Hidden by setting, then closed.
        app.settings.folder.show_list = false;
        assert_eq!(app.layout(), whole);
        app.settings.folder.show_list = true;
        assert!(app.dispatch_file("file.closeFolder"));
        assert_eq!(app.layout(), whole);
        assert!(app.view.open_folder_state().is_none());
        assert_eq!(active(&app).as_ref(), Some(&a), "open files stay open");
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_folder_given_as_a_file_opens_as_the_folder_and_leaves_no_tab() {
        let (mut app, rx, root) = worker_host("draft");
        let project = project(&root);
        let (tabs, before) = (app.view.session().tabs().len(), app.view.active_id());
        // `kwil <folder>` and a drop both arrive here.
        app.view.open_path(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &project.join("b.txt")));
        until(&mut app, &rx, |app| app.view.session().tabs().len() == tabs);
        assert_eq!(app.view.active_id(), before, "the tab that was active is active again");
        assert_eq!(app.view.open_folder_state().unwrap().root, project);
        worker_stop(app, rx, root);
    }

    fn loaded(app: &App, path: &Path) -> bool {
        let tab = app.view.session().tabs().iter().find(|tab| tab.path.as_deref() == Some(path));
        tab.and_then(|tab| app.view.view(tab.id)).is_some_and(|view| view.editor().is_some())
    }

    #[test]
    fn a_file_opened_after_a_folder_stays_in_front() {
        let (mut app, rx, root) = worker_host("draft");
        let project = project(&root);
        let (b, other) = (project.join("b.txt"), root.join("other"));
        std::fs::create_dir(&other).unwrap();
        // `kwil project other b.txt`, or all of them dropped at once.
        for path in [&project, &other, &b] {
            app.view.open_path(path.clone()).unwrap();
        }
        until(&mut app, &rx, |app| app.view.session().tabs().len() == 2 && loaded(app, &b));
        assert_eq!(active(&app).as_ref(), Some(&b));
        assert_eq!(app.view.open_folder_state().unwrap().root, other);
        // Two folders in a row lead back to the tab before them.
        app.view.open_path(project.clone()).unwrap();
        app.view.open_path(root.join("other")).unwrap();
        until(&mut app, &rx, |app| app.view.session().tabs().len() == 2);
        assert_eq!(active(&app).as_ref(), Some(&b));
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_tab_chosen_while_a_folder_is_checked_stays_in_front() {
        let (mut app, rx, root) = worker_host("draft");
        let project = project(&root);
        let (a, b) = (project.join("src/a.rs"), project.join("b.txt"));
        for file in [&a, &b] {
            app.view.open_path(file.clone()).unwrap();
            until(&mut app, &rx, |app| loaded(app, file));
        }
        let chosen = app.view.session().tabs().iter().find(|tab| tab.path.as_ref() == Some(&a)).unwrap().id;
        app.view.open_path(project.clone()).unwrap();
        assert!(app.view.activate(chosen));
        until(&mut app, &rx, |app| app.view.open_folder_state().is_some() && app.view.session().tabs().len() == 3);
        assert_eq!(app.view.active_id(), chosen, "typing goes on where it was");
        worker_stop(app, rx, root);
    }

    /// Opens `b.txt` of a project from the list, which then has the keyboard.
    fn focused_list() -> (App, std::sync::mpsc::Receiver<UserEvent>, PathBuf, PathBuf) {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        let b = project.join("b.txt");
        app.view.open_folder(project).unwrap();
        until(&mut app, &rx, |app| listed(app, &b));
        click(&mut app, &b);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&b));
        app.folder_focus(true);
        assert!(app.folder_has_keys());
        (app, rx, root, b)
    }
    fn control(app: &mut App, key: &str) {
        press(app, Key::Character(key.into()), None, ModifiersState::CONTROL);
    }
    /// Typed letters arrive in the active text.
    fn typing_arrives(app: &mut App, rx: &std::sync::mpsc::Receiver<UserEvent>, after: &str) {
        until(app, rx, |app| app.view.editor().is_some_and(|editor| !editor.has_pending_edit_receipt()));
        let length = |app: &App| app.view.editor().unwrap().document().snapshot().len();
        let before = length(app);
        text(app, "hi");
        assert_eq!(length(app), before + 2, "{after}");
        app.view.sync_all();
        until(app, rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
    }

    #[test]
    fn typing_goes_to_whatever_was_opened_or_chosen_from_the_list() {
        use kwil_core_commands::palette::PaletteAction;
        let (mut app, rx, root, b) = focused_list();
        let a = root.join("project/src/a.rs");
        let first = app.view.session().tabs()[0].id.0;
        type Step = (&'static str, Box<dyn Fn(&mut App)>);
        let open = |path: &Path| {
            let path = path.to_owned();
            Box::new(move |app: &mut App| app.palette_action(PaletteAction::OpenFile(path.clone())))
        };
        let steps: Vec<Step> = vec![
            ("Ctrl+N", Box::new(|app| control(app, "n"))),
            ("File > New", Box::new(|app| app.run_menu_command(None, "file.new"))),
            ("a file from the finder", open(&a)),
            ("the same file again", open(&a)),
            ("a tab from the palette", Box::new(move |app| app.palette_action(PaletteAction::ActivateTab(first)))),
            ("the same tab again", Box::new(move |app| app.palette_action(PaletteAction::ActivateTab(first)))),
            ("Ctrl+Tab", Box::new(|app| press(app, Key::Named(NamedKey::Tab), None, ModifiersState::CONTROL))),
            ("a click in the list", Box::new(move |app| click(app, &b))),
        ];
        for (name, step) in steps {
            app.folder_focus(true);
            paint(&mut app);
            assert!(app.folder_has_keys(), "{name}");
            step(&mut app);
            typing_arrives(&mut app, &rx, name);
        }
        app.view.file_command("file.saveAll").unwrap();
        app.view.cancel_file_prompt();
        until(&mut app, &rx, |app| !app.view.file_saves_pending());
        worker_stop(app, rx, root);
    }

    #[test]
    fn the_prompts_of_the_hex_view_open_from_the_list_and_take_what_is_typed() {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        let bytes = project.join("data.bin");
        std::fs::write(&bytes, [0_u8; 512]).unwrap();
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &bytes));
        app.view.open_hex_path(bytes.clone(), 20).unwrap();
        let idle = |app: &App| !app.view.document_busy(app.view.active_id()) && app.view.recovery_notice().is_none();
        until(&mut app, &rx, |app| app.view.hex_active() && idle(app));
        paint(&mut app);
        let prompt = |app: &App| app.view.hex_session().is_some_and(|session| session.prompt_open());
        let goto: fn(&mut App) = |app| control(app, "g");
        let menu: fn(&mut App) = |app| app.run_menu_command(None, "navigation.goToLine");
        let find: fn(&mut App) = |app| control(app, "f");
        for (name, open, typed) in
            [("Ctrl+G", goto, "0x1f"), ("Go to Line in the menu", menu, "0x1f"), ("Ctrl+F", find, "00")]
        {
            app.folder_focus(true);
            assert!(app.folder_has_keys() && app.hex_body_blocked());
            // As after any frame, the hex view knows that the list has the keyboard.
            app.apply(Damage::default());
            open(&mut app);
            assert!(prompt(&app), "{name}");
            app.apply(Damage::default());
            assert!(prompt(&app), "{name}: it also stays open");
            text(&mut app, typed);
            named(&mut app, NamedKey::Enter, false);
            until(&mut app, &rx, idle);
            if typed == "0x1f" {
                assert_eq!(app.view.hex_session().unwrap().view().cursor(), 0x1f, "{name}");
            }
            named(&mut app, NamedKey::Escape, false);
            named(&mut app, NamedKey::Home, false);
            assert!(!app.view.tab_dirty(app.view.active_id()), "{name}: no byte was typed over");
        }
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_key_sequence_ends_when_the_keyboard_changes_place() {
        let (mut app, rx, root, _) = focused_list();
        let bind = |keys: &str, command: &str| kwil_core_commands::Binding {
            keys: keys.into(),
            command: command.into(),
            context: None,
            mode: None,
        };
        let bindings = [bind("ctrl+k m", "edit.deleteLine"), bind("ctrl+k j", "theme.select")];
        let preset = kwil_core_commands::Preset::VsCode;
        app.keys = Some(kwil_core_commands::keymap::KeymapEngine::new(preset, &bindings).unwrap());
        let body = |app: &App| app.view.editor().unwrap().document().snapshot().len();
        // From the list to the text, and from the text to the list and back.
        control(&mut app, "k");
        named(&mut app, NamedKey::Escape, false);
        text(&mut app, "m");
        assert_eq!(body(&app), 3, "a letter, not the end of a sequence");
        control(&mut app, "k");
        app.folder_focus(true);
        named(&mut app, NamedKey::Tab, false);
        text(&mut app, "m");
        assert_eq!(body(&app), 4);
        app.folder_focus(true);
        control(&mut app, "k");
        app.pointer = (app.body_area().x + 50, app.body_area().y + 5);
        assert!(!app.folder_mouse(), "a click into the text");
        text(&mut app, "m");
        assert_eq!(body(&app), 5);
        // In the list it works as anywhere, except for the text.
        app.folder_focus(true);
        control(&mut app, "k");
        text(&mut app, "j");
        assert!(app.themes.is_open());
        app.palette_input(kwil_view_model::palette_session::PaletteInput::Cancel);
        control(&mut app, "k");
        text(&mut app, "m");
        assert_eq!((body(&app), app.view.notice()), (5, NOT_FOR_THE_TEXT), "and it says why nothing happens");
        control(&mut app, "k");
        named(&mut app, NamedKey::ArrowDown, false);
        text(&mut app, "j");
        assert!(!app.keys.as_ref().unwrap().in_sequence(), "a key of the list ends it");
        named(&mut app, NamedKey::Escape, false);
        assert_eq!(app.view.notice(), "", "the hint goes with the keyboard");
        app.view.sync_all();
        until(&mut app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
        app.view.file_command("file.save").unwrap();
        until(&mut app, &rx, |app| !app.view.editor().unwrap().document().is_dirty());
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_listed_file_that_became_a_folder_does_not_replace_the_open_one() {
        let (mut app, rx, root, b) = focused_list();
        let project = root.join("project");
        let turned = project.join("turned");
        std::fs::write(&turned, "x").unwrap();
        app.folder.list.refresh();
        until(&mut app, &rx, |app| listed(app, &turned));
        std::fs::remove_file(&turned).unwrap();
        std::fs::create_dir(&turned).unwrap();
        let (row, tabs) = (row_of(&app.folder, &turned), app.view.session().tabs().len());
        app.folder.list.select(row);
        named(&mut app, NamedKey::Enter, false);
        let folder = |row: &Row| row.path == turned && matches!(row.kind, RowKind::Folder { .. });
        until(&mut app, &rx, |app| app.folder.list.rows().iter().any(folder));
        until(&mut app, &rx, |app| app.view.session().tabs().len() == tabs);
        assert_eq!(app.view.open_folder_state().unwrap().root, project);
        assert_eq!(active(&app).as_ref(), Some(&b));
        assert!(app.view.notice().contains("a folder by now"), "{}", app.view.notice());
        // The same path opened by the user is a folder like any other.
        app.view.open_path(turned.clone()).unwrap();
        until(&mut app, &rx, |app| app.view.open_folder_state().unwrap().root == turned);
        until(&mut app, &rx, |app| app.view.session().tabs().len() == tabs);
        worker_stop(app, rx, root);
    }

    #[test]
    fn a_list_without_room_waits_for_no_frame() {
        let (mut app, rx, root, _) = focused_list();
        app.folder_frame();
        app.pending = Damage::default();
        app.folder.dirty = true;
        assert!(app.folder_frame().is_some() && app.folder.dirty && !app.pending.full, "the list paints itself");
        app.size.1 = 150;
        app.folder.dirty = true;
        assert_eq!(app.folder_frame(), None);
        assert!(!app.folder.dirty && app.pending.full, "the text takes its place, and then nothing is left to paint");
        worker_stop(app, rx, root);
    }

    #[test]
    fn no_key_of_the_focused_list_changes_the_text() {
        use kwil_core_commands::Preset;
        let (mut app, rx, root, _) = focused_list();
        // Something to undo, and a selection that would be indented or replaced.
        let args = CommandArgs { text: Some("one two\nthree\n".into()), ..Default::default() };
        app.view.execute("edit.insert", &args, 1).unwrap();
        app.view.sync_all();
        until(&mut app, &rx, |app| !app.view.editor().unwrap().has_pending_edit_receipt());
        let selection = kwil_view_model::Cursor { anchor: 0, head: 9, desired_column: None };
        // Of every open file: shortcuts still change and move tabs.
        let state = |app: &App| {
            let mut ids = tabs::ids(&app.view);
            ids.sort_by_key(|id| id.0);
            let editors = ids.into_iter().filter_map(|id| app.view.view(id)?.editor());
            editors.map(|e| (e.document().revision(), e.primary_cursor().selection())).collect::<Vec<_>>()
        };
        app.view.editor_mut().unwrap().set_cursors(vec![selection], 0).unwrap();
        let (tab, before) = (app.view.active_id(), state(&app));
        let (none, shift) = (ModifiersState::empty(), ModifiersState::SHIFT);
        let (control, alt) = (ModifiersState::CONTROL, ModifiersState::ALT);
        let every = [none, shift, control, alt, control | shift, control | alt, alt | shift];
        let keys = [
            NamedKey::Tab,
            NamedKey::Enter,
            NamedKey::Space,
            NamedKey::Backspace,
            NamedKey::Delete,
            NamedKey::Insert,
            NamedKey::ArrowUp,
            NamedKey::ArrowDown,
            NamedKey::ArrowLeft,
            NamedKey::ArrowRight,
            NamedKey::Home,
            NamedKey::End,
            NamedKey::PageUp,
            NamedKey::PageDown,
        ];
        for (preset, mode) in [
            (Preset::VsCode, None),
            (Preset::NotepadPlusPlus, None),
            (Preset::Vim, Some("mode.normal")),
            (Preset::Vim, Some("mode.insert")),
        ] {
            app.settings.keymap = preset;
            let mut engine = kwil_core_commands::keymap::KeymapEngine::new(preset, &[]).unwrap();
            if let Some(mode) = mode {
                engine.invoke_named(mode);
            }
            app.keys = Some(engine);
            let named = keys.iter().flat_map(|key| every.map(|mods| (Key::Named(*key), None, mods)));
            // Without the letters that open, save, close or use the clipboard.
            let typed = ["d", "e", "i", "k", "l", "u", "x", "y", "z", "/", "[", "]", ">", "\u{40}"].iter();
            let typed = typed.flat_map(|text| {
                let clipboard = |mods: ModifiersState| *text == "x" && mods.control_key();
                let mods = every.into_iter().filter(move |mods| !clipboard(*mods));
                mods.map(|mods| (Key::Character((*text).into()), Some(*text), mods))
            });
            for (key, text, mods) in named.chain(typed) {
                app.close_search();
                app.menu_set(menu::State::Closed, false);
                app.palette_input(kwil_view_model::palette_session::PaletteInput::Cancel);
                app.view.activate(tab);
                // The file itself stays selected, so Enter opens no other one.
                let row = app.folder.list.rows().iter().position(|row| row.name == "b.txt").unwrap();
                app.folder.list.select(row);
                app.folder_focus(true);
                assert!(app.folder_has_keys());
                press(&mut app, key.clone(), text, mods);
                assert_eq!(state(&app), before, "{preset:?} {mode:?} {mods:?} {key:?}");
            }
        }
        // Tab and Shift+Tab lead to the text. Held longer, they still change nothing.
        for (key, mods) in [(NamedKey::Tab, none), (NamedKey::Tab, shift), (NamedKey::Enter, none)] {
            app.keys = None;
            app.settings.keymap = Preset::VsCode;
            app.folder_focus(true);
            press(&mut app, Key::Named(key), None, mods);
            assert!(!app.folder.focused, "{key:?} goes to the text");
            let held = HostKey { logical_key: Key::Named(key), text: None, repeat: true };
            app.key_after_settings(None, &held);
            assert_eq!(state(&app), before, "{key:?} is still held");
        }
        // Pressed again in the text it edits as always.
        press(&mut app, Key::Named(NamedKey::Tab), None, none);
        assert_ne!(state(&app), before);
        app.view.sync_all();
        app.view.file_command("file.save").unwrap();
        until(&mut app, &rx, |app| !app.view.editor().unwrap().document().is_dirty());
        worker_stop(app, rx, root);
    }

    #[test]
    fn an_edit_command_from_a_menu_goes_to_the_text_and_takes_the_keyboard_there() {
        let (mut app, rx, root, _) = focused_list();
        app.run_menu_command(None, "edit.selectAll");
        assert_eq!(app.view.editor().unwrap().primary_cursor().selection(), 0..2);
        assert!(!app.folder.focused);
        app.folder_focus(true);
        app.run_menu_command(None, "view.zoomIn");
        assert!(app.folder.focused, "a command of the window leaves the keyboard where it is");
        // Hex bytes are not typed either while the list has the keyboard.
        assert!(app.hex_body_blocked());
        app.folder_focus(false);
        assert!(!app.hex_body_blocked());
        worker_stop(app, rx, root);
    }

    #[test]
    fn composed_text_reaches_the_finder_go_to_line_and_the_theme_picker_from_the_list() {
        let (mut app, rx, root, _) = focused_list();
        let wake = std::sync::Arc::new(|| {});
        let session = kwil_view_model::palette_session::PaletteSession::new(root.clone(), wake).unwrap();
        app.palette = Some(session);
        for command in ["view.commandPalette", "navigation.goToLine", "theme.select"] {
            app.folder_focus(true);
            assert!(matches!(app.ime_capture(), ime::Destination::Cancelled));
            assert!(app.dispatch_theme(command) || app.dispatch_palette(command));
            assert!(app.palette_open() && !app.folder_has_keys());
            assert!(matches!(app.ime_capture(), ime::Destination::Palette { .. }), "{command}");
            app.palette_input(kwil_view_model::palette_session::PaletteInput::Cancel);
            assert!(!app.palette_open());
        }
        app.palette = None;
        worker_stop(app, rx, root);
    }

    #[test]
    fn arrow_keys_stay_in_the_focused_list_whatever_is_shown_beside_it() {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        let (readme, log) = (project.join("README.md"), project.join("run.log"));
        std::fs::write(&readme, "# title\n\ntext\n").unwrap();
        std::fs::write(&log, "12:00 INFO one\n12:01 INFO two\n").unwrap();
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &log));
        let step = |app: &mut App, beside: &str| {
            app.folder_focus(true);
            assert!(app.folder_has_keys(), "{beside}");
            app.folder.list.select(0);
            named(app, NamedKey::ArrowDown, false);
            assert_eq!(app.folder.list.selected(), 1, "{beside}");
        };
        click(&mut app, &readme);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&readme));
        app.dispatch_markdown("view.markdownPreview");
        assert_eq!(app.markdown_mode(), markdown_ui::Mode::Preview);
        step(&mut app, "Markdown preview");
        app.dispatch_markdown("view.markdownText");
        app.view.compare.open = true;
        step(&mut app, "comparison");
        named(&mut app, NamedKey::Escape, false);
        assert!(app.view.compare.open && !app.folder.focused, "Esc leaves the list first");
        app.view.compare.open = false;
        click(&mut app, &log);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&log));
        // The log filter takes the keyboard when it opens and gives it to a click.
        app.folder_focus(true);
        app.run_menu_command(None, "log.filter");
        assert!(app.logs.is_open() && !app.folder.focused);
        step(&mut app, "log filter");
        app.close_logs();
        worker_stop(app, rx, root);
    }

    #[test]
    fn opening_a_folder_shows_a_hidden_list() {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        app.settings.folder.show_list = false;
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &project.join("b.txt")));
        assert!(app.folder_area().is_some(), "it is what the user asked for");
        // Hidden again, and opened once more from the menu.
        assert!(app.dispatch_folder("view.toggleFolderList"));
        assert!(app.folder_area().is_none());
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| app.folder_area().is_some());
        // Hidden, it stays so, whatever else happens.
        assert!(app.dispatch_folder("view.toggleFolderList"));
        app.view.open_path(project.join("b.txt")).unwrap();
        until(&mut app, &rx, |app| active(app).is_some());
        assert!(app.folder_area().is_none());
        worker_stop(app, rx, root);
    }

    #[test]
    fn without_a_list_there_is_nothing_to_paint() {
        let (mut app, rx, root) = worker_host("");
        let b = project(&root).join("b.txt");
        app.view.open_path(b.clone()).unwrap();
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&b));
        app.sync_file_ui();
        app.take_overlay_paint();
        app.search_dirty = false;
        assert!(!app.folder.dirty && !app.overlay_paint_pending());
        worker_stop(app, rx, root);
    }

    #[test]
    fn show_more_leaves_the_view_on_the_next_files_and_the_wheel_moves_the_hover() {
        let (mut app, rx, root) = worker_host("");
        let folder = root.join("many");
        std::fs::create_dir(&folder).unwrap();
        for n in 0..kwil_view_model::folder_list::PAGE + 30 {
            std::fs::write(folder.join(format!("f{n:04}")), "").unwrap();
        }
        app.view.open_folder(folder).unwrap();
        until(&mut app, &rx, |app| app.folder.list.rows().len() > 1);
        let area = paint(&mut app);
        app.folder_wheel(i64::MAX / 2);
        let (scroll, more) = (app.folder.scroll, app.folder.list.rows().len() - 1);
        let row = row_rect(area, more - scroll, &app.ui);
        app.pointer = (row.x + row.w / 2, row.y + row.h / 2);
        assert!(app.folder_mouse());
        until(&mut app, &rx, |app| app.folder.list.rows().len() > more + 1);
        assert_eq!((app.folder.scroll, app.folder.list.selected()), (scroll, more));
        assert_eq!(app.folder.list.rows()[more].name, format!("f{more:04}"), "it follows the last file shown before");
        app.folder_track();
        app.folder_wheel(-3);
        assert_eq!(app.folder.hover, Some(Target::Row(more - 3)), "the row that is under the pointer now");
        worker_stop(app, rx, root);
    }

    #[test]
    fn every_text_of_the_list_is_readable_in_both_themes() {
        use kwil_core_commands::theme::{Scheme, Theme};
        for scheme in [Scheme::Dark, Scheme::Light] {
            let c = Colors::new(&Theme::builtin(scheme));
            for kind in [
                RowKind::Folder { open: true },
                RowKind::LinkedFolder,
                RowKind::File,
                RowKind::More,
                RowKind::Note("Folder is gone"),
            ] {
                let ratio = chrome::contrast(text_color(&kind, false, &c), c.sidebar);
                assert!(ratio >= 4.5, "{scheme:?} {kind:?} {ratio:.2}");
            }
        }
    }

    #[test]
    fn dragging_the_edge_changes_the_width_inside_its_bounds() {
        let (mut app, rx, root) = worker_host("");
        let project = project(&root);
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &project.join("b.txt")));
        let area = paint(&mut app);
        app.pointer = (area.x + area.w - 1, area.y + area.h / 2);
        assert_eq!(app.folder_target(app.pointer), Some(Target::Edge));
        assert!(app.folder_mouse());
        let mut widths = Vec::new();
        for x in [area.w - 31, 0, app.size.0] {
            app.pointer.0 = x;
            assert!(app.folder_drag());
            widths.push(app.folder_area().unwrap().w);
        }
        assert_eq!(widths[0], area.w - 30, "the edge stays under the pointer");
        assert_eq!(widths[1], app.ui.dip(MIN_DIP));
        assert_eq!(widths[2], app.size.0 / 3);
        assert!(app.folder_release() && !app.folder_drag());
        worker_stop(app, rx, root);
    }
}
