//! The folder list at the left of the text: a visual and input adapter over
//! the shared `FolderList`. It exists only while a folder is open, so a single
//! file keeps the whole window. With vertical tabs it shares their column.
use super::*;
use crate::canvas::Canvas;
use chrome::Metrics;
use desktop::{Colors, RowLook, RowState, Sizes};
use kwil_core_commands::settings::TabLayout;
use kwil_view_model::TabArea;
use kwil_view_model::folder_list::{FolderList, RowKind};
use std::path::PathBuf;

const MIN_DIP: f64 = 120.0;
/// Rows of the list that vertical tabs always leave visible, header included.
const MIN_ROWS: usize = 4;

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
            current: None,
            scroll: 0,
            visible: 1,
            revealed: None,
        }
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
        let (text, color) = match &row.kind {
            RowKind::Folder { .. } | RowKind::File => (row.name.as_str(), if current { c.fg } else { c.muted }),
            RowKind::More => (row.name.as_str(), c.accent),
            RowKind::Note(note) => (note.as_str(), c.faint),
        };
        desktop::label(pixels, stride, font, clip, text, if folder.is_some() { c.fg } else { color });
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

impl App {
    pub(super) fn folder_shown(&self) -> bool {
        self.settings.folder.show_list && self.folder.list.root().is_some()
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
        self.folder.dirty = true;
        self.accessibility_dirty = true;
        self.request_frame();
    }
    /// Bring the list in line with the session, which knows the open folder,
    /// and with the active file. Reads nothing itself.
    pub(super) fn folder_sync(&mut self) {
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
        let current = self.view.tab_path(self.view.active_id());
        if self.folder.current != current {
            if let Some(path) = &current {
                self.folder.list.saved(path);
            }
            self.folder.current = current;
            self.folder_redraw();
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
        if focused {
            self.search_unfocus();
            self.folder.revealed = None;
        }
        self.folder_redraw();
    }
    fn folder_activate(&mut self, row: usize, to_text: bool) {
        match self.folder.list.activate(row) {
            Some(path) => self.folder_open_file(path, to_text),
            None => self.folder_changed(),
        }
    }
    fn folder_open_file(&mut self, path: PathBuf, to_text: bool) {
        if let Err(error) = self.view.open_path(path) {
            self.view.set_notice(format!("Open failed: {error}"));
        }
        // The comparison would cover the file.
        self.view.compare.close();
        self.folder_focus(!to_text);
        self.sync_file_ui();
        self.apply(Damage { full: true, status: true, ..Default::default() });
    }
    /// Keys of the focused list. Shortcuts and Alt keys pass through.
    pub(super) fn folder_key(&mut self, event: &HostKey<'_>) -> bool {
        if self.menu.state.is_open() || !self.folder_has_keys() {
            return false;
        }
        if self.mods.control_key() || self.mods.super_key() || self.mods.alt_key() {
            return false;
        }
        let page = self.folder.visible as isize;
        match event.logical_key {
            Key::Named(NamedKey::ArrowDown) => self.folder.list.step(1),
            Key::Named(NamedKey::ArrowUp) => self.folder.list.step(-1),
            Key::Named(NamedKey::PageDown) => self.folder.list.step(page),
            Key::Named(NamedKey::PageUp) => self.folder.list.step(-page),
            Key::Named(NamedKey::Home) => self.folder.list.step(isize::MIN),
            Key::Named(NamedKey::End) => self.folder.list.step(isize::MAX),
            Key::Named(NamedKey::ArrowLeft) => self.folder.list.fold(false),
            Key::Named(NamedKey::ArrowRight) => self.folder.list.fold(true),
            Key::Named(NamedKey::Enter) => {
                self.folder_activate(self.folder.list.selected(), true);
                return true;
            }
            Key::Named(NamedKey::Escape) => {
                self.folder_focus(false);
                return true;
            }
            // Letters never edit the text while the list has the keyboard.
            Key::Character(_) | Key::Named(NamedKey::Space | NamedKey::Backspace | NamedKey::Delete) => return true,
            _ => return false,
        }
        self.folder_changed();
        true
    }
    /// Typing goes to the list, so nothing may edit the text meanwhile.
    pub(super) fn folder_has_keys(&self) -> bool {
        self.folder.focused && self.folder.painted.is_some() && self.folder_shown()
    }
    pub(super) fn folder_mouse(&mut self) -> bool {
        if self.surface_at(self.pointer) != Layer::Folder {
            self.folder_focus(false);
            return false;
        }
        match self.folder_target(self.pointer) {
            Some(Target::Row(row)) => {
                self.folder_focus(true);
                self.folder_activate(row, false);
            }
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
        // goes. The setting itself arrives with the saved settings.
        let show = !self.settings.folder.show_list;
        self.dispatch_settings(command);
        self.folder_focus(show);
        true
    }
    /// Rows for assistive technology: display text, depth, open state and
    /// whether it is the keyboard position.
    pub(super) fn folder_rows(&self) -> impl Iterator<Item = (usize, String, Option<bool>, bool)> + '_ {
        let list = &self.folder.list;
        list.rows().iter().enumerate().skip(self.folder.scroll).take(self.folder.visible).map(|(index, row)| {
            let open = if let RowKind::Folder { open } = row.kind { Some(open) } else { None };
            let name = if let RowKind::Note(note) = &row.kind { note.clone() } else { row.name.clone() };
            (index, name, open, index == list.selected())
        })
    }
    pub(super) fn folder_press(&mut self, row: usize) {
        self.folder_focus(true);
        self.folder_activate(row, false);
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
        let whole = app.layout();
        assert!(app.folder_area().is_none(), "one file looks like Notepad");
        app.view.open_folder(project.clone()).unwrap();
        until(&mut app, &rx, |app| listed(app, &b));
        let area = paint(&mut app);
        assert_eq!((app.layout().body.x, app.body_area().x), (area.w, area.w), "the text moves right");
        assert_eq!(app.folder.list.title(), "project");
        // A click opens a folder or a file; the keyboard stays in the list.
        click(&mut app, &source);
        until(&mut app, &rx, |app| listed(app, &a));
        assert_eq!(
            app.view.open_folder_state().unwrap().expanded,
            std::slice::from_ref(&source),
            "remembered in the session"
        );
        click(&mut app, &b);
        until(&mut app, &rx, |app| active(app).as_ref() == Some(&b));
        assert!(app.folder.focused);
        assert_eq!(app.folder.current.as_ref(), Some(&b), "the open file is the highlighted one");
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
