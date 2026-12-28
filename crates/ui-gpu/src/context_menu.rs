//! Editor and tab context actions share the normal command path and retain
//! source identity.
use super::*;
use kwil_core_syntax::logs::Level;
use kwil_view_model::{SessionDocumentId, TabAction, TabArea};
#[derive(Clone, Copy)]
enum Action {
    Command(&'static str),
    Level(Option<Level>),
    Tab(TabCommand),
}
/// Right-click on a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabCommand {
    Close,
    CloseOthers,
    CloseToRight,
    CloseSaved,
    CloseAll,
    Save,
    Reload,
    CompareSaved,
    CopyPath,
    Reveal,
}
struct Item {
    label: String,
    action: Action,
    enabled: bool,
    icon: Option<icons::Icon>,
    /// First item of a group: a separator line is drawn above it.
    group: bool,
}
impl Item {
    /// The registered command this item runs, for its shortcut label.
    fn command(&self) -> Option<&'static str> {
        match self.action {
            Action::Command(command) => Some(command),
            Action::Tab(TabCommand::Close) => Some("file.close"),
            Action::Tab(TabCommand::CloseAll) => Some("file.closeAll"),
            Action::Tab(TabCommand::Save) => Some("file.save"),
            Action::Tab(TabCommand::Reload) => Some("file.reload"),
            Action::Tab(TabCommand::CompareSaved) => Some("compare.saved"),
            Action::Tab(_) | Action::Level(_) => None,
        }
    }
}
#[derive(Default)]
pub(super) struct Context {
    source: Option<(kwil_view_model::SessionDocumentId, u64, u64)>,
    anchor: (usize, usize),
    items: Vec<Item>,
    rows: Vec<(usize, Rect)>,
    selected: Option<usize>,
    scroll: usize,
    max_scroll: usize,
    up: Option<TabArea>,
    down: Option<TabArea>,
    reveal: bool,
    surface: Option<(usize, usize, u64)>,
    /// Set for a tab's context menu: the tab it acts on.
    tab: Option<SessionDocumentId>,
}
impl Context {
    #[cfg(feature = "frame-harness")]
    pub fn probe_labels(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|item| item.label.as_str())
    }
    pub fn is_open(&self) -> bool {
        self.source.is_some()
    }
    pub fn interactive_at(&self, pointer: (usize, usize)) -> bool {
        self.up.is_some_and(|s| s.contains(pointer.0, pointer.1))
            || self.down.is_some_and(|s| s.contains(pointer.0, pointer.1))
            || self
                .rows
                .iter()
                .find(|(_, r)| r.contains(pointer))
                .and_then(|(index, _)| self.items.get(*index))
                .is_some_and(|item| item.enabled)
    }
}

fn step_enabled(items: &[Item], from: Option<usize>, forward: bool) -> Option<usize> {
    let count = items.len();
    if count == 0 {
        return None;
    }
    let start = match (from, forward) {
        (Some(i), true) => i + 1,
        (Some(i), false) => i + count - 1,
        (None, true) => 0,
        (None, false) => count - 1,
    };
    (0..count)
        .map(|k| if forward { (start + k) % count } else { (start + count - k) % count })
        .find(|&i| items[i].enabled)
}
impl App {
    fn context_source(&self) -> Option<(kwil_view_model::SessionDocumentId, u64, u64)> {
        Some((self.view.active_id(), self.view.editor()?.document().revision(), self.view.input_epoch()))
    }
    pub(super) fn close_context(&mut self) {
        if self.context.is_open() {
            self.context = Context::default();
            self.menu_dirty = true;
            self.request_frame();
        }
    }
    pub(super) fn open_context(&mut self) {
        if self.file_modal()
            || self.save_path.is_some()
            || self.settings_open()
            || self.palette_open()
            || self.search_area.is_some_and(|area| area.contains(self.pointer))
            || self.logs.is_open()
            || self.welcome.visible()
        {
            return;
        }
        let Some(frame) = &self.chrome_frame else { return };
        if let Some(slot) = frame.geometry.slots.iter().find(|slot| slot.area.contains(self.pointer.0, self.pointer.1))
        {
            let document = slot.document;
            self.open_tab_context(document);
            return;
        }
        if !frame.geometry.text.contains(self.pointer.0, self.pointer.1) {
            return;
        }
        let Some(source) = self.context_source() else { return };
        let available = self.menu_available();
        let preview = self.markdown_mode() == markdown_ui::Mode::Preview;
        let mut items = Vec::with_capacity(9);
        for (label, command, icon, group) in [
            ("Undo", "edit.undo", icons::Icon::Undo, false),
            ("Redo", "edit.redo", icons::Icon::Redo, false),
            ("Cut", "edit.cut", icons::Icon::Cut, true),
            ("Copy", "edit.copy", icons::Icon::Copy, false),
            ("Paste", "edit.paste", icons::Icon::Paste, false),
            ("Select All", "edit.selectAll", icons::Icon::SelectAll, true),
        ] {
            let enabled = menu::enabled(&available, command) && (!preview || command == "edit.copy");
            items.push(Item {
                label: label.into(),
                action: Action::Command(command),
                enabled,
                icon: Some(icon),
                group,
            });
        }
        let row = self.pointer.1.saturating_sub(self.body_area().y) / self.ch().max(1);
        let level = self
            .view
            .line(row)
            .filter(|_| self.view.line_offset(row) == 0)
            .and_then(|line| kwil_core_syntax::logs::metadata(line).level);
        if self.is_log_document()
            && let Some(level) = level
        {
            items.push(Item {
                label: format!("Filter log: {}", level.label()),
                action: Action::Level(Some(level)),
                enabled: true,
                icon: Some(icons::Icon::Filter),
                group: true,
            });
        }
        if self.is_log_document() {
            items.push(Item {
                label: "Show all log levels".into(),
                action: Action::Level(None),
                enabled: true,
                icon: None,
                group: level.is_none(),
            });
        }
        if self.is_markdown_document() {
            for (label, command, icon) in [
                ("Markdown: Text", "view.markdownText", icons::Icon::Text),
                ("Markdown: Preview", "view.markdownPreview", icons::Icon::Markdown),
                ("Markdown: Split", "view.markdownSplit", icons::Icon::Split),
            ] {
                let group = command == "view.markdownText";
                let (action, icon) = (Action::Command(command), Some(icon));
                items.push(Item { label: label.into(), action, enabled: true, icon, group });
            }
        }
        self.show_context(source, None, items);
    }
    /// Close, close several, save, reload, compare, copy the path, or show the
    /// file in the system's file manager.
    pub(super) fn open_tab_context(&mut self, document: SessionDocumentId) {
        let ids = tabs::ids(&self.view);
        let Some(at) = ids.iter().position(|id| *id == document) else { return };
        let path = self.view.tab_path(document);
        let file = path.is_some();
        let mut items = Vec::with_capacity(10);
        let saved = ids.iter().any(|id| !self.view.tab_dirty(*id));
        for (label, command, enabled, icon) in [
            ("Close", TabCommand::Close, true, Some(icons::Icon::Close)),
            ("Close Others", TabCommand::CloseOthers, ids.len() > 1, None),
            ("Close to the Right", TabCommand::CloseToRight, at + 1 < ids.len(), None),
            ("Close Saved", TabCommand::CloseSaved, saved, None),
            ("Close All", TabCommand::CloseAll, true, None),
            ("Save", TabCommand::Save, self.view.tab_dirty(document), Some(icons::Icon::Save)),
            ("Reload from Disk", TabCommand::Reload, file, Some(icons::Icon::Refresh)),
            ("Compare with Saved", TabCommand::CompareSaved, file, Some(icons::Icon::Split)),
            ("Copy Path", TabCommand::CopyPath, file, Some(icons::Icon::Copy)),
            (REVEAL_LABEL, TabCommand::Reveal, file, Some(icons::Icon::Open)),
        ] {
            let group = matches!(command, TabCommand::Save | TabCommand::CopyPath);
            items.push(Item { label: label.into(), action: Action::Tab(command), enabled, icon, group });
        }
        self.show_context((document, 0, 0), Some(document), items);
    }
    fn show_context(
        &mut self,
        source: (SessionDocumentId, u64, u64),
        tab: Option<SessionDocumentId>,
        items: Vec<Item>,
    ) {
        self.menu_set(menu::State::Closed, false);
        let mode = self.keys.as_ref().map_or(kwil_core_commands::Mode::Insert, |keys| keys.mode());
        self.menu.refresh_labels(self.settings.keymap, &self.settings.bindings, mode);
        // Opened with the pointer: nothing is highlighted until it or a key moves.
        let selected = None;
        self.context =
            Context { source: Some(source), anchor: self.pointer, items, selected, tab, ..Default::default() };
        self.drag = None;
        self.selecting = false;
        self.composing = false;
        self.ime_destination = Some(ime::Destination::Cancelled);
        if let Some(keys) = &mut self.keys {
            keys.cancel_pending();
        }
        self.menu_dirty = true;
        self.request_frame();
    }
    /// After opening from the keyboard, Enter runs the highlighted item.
    pub(super) fn context_select_first(&mut self) {
        if self.context.is_open() {
            self.context.selected = step_enabled(&self.context.items, None, true);
        }
    }
    fn context_activate(&mut self, index: usize) {
        let tab = self.context.tab;
        // A tab menu stays valid while its tab exists; the editor menu while
        // its document, revision and input are unchanged.
        let valid = match tab {
            Some(document) => tabs::ids(&self.view).contains(&document),
            None => self.context_source() == self.context.source,
        };
        let action = self.context.items.get(index).filter(|item| item.enabled).map(|item| item.action);
        self.close_context();
        if !valid {
            return;
        }
        match action {
            Some(Action::Command(command)) => {
                self.palette_action(kwil_core_commands::palette::PaletteAction::Command(command))
            }
            Some(Action::Level(level)) => self.filter_log_level(level),
            Some(Action::Tab(command)) => {
                if let Some(document) = tab {
                    self.tab_command(document, command);
                }
            }
            None => {}
        }
    }
    fn tab_command(&mut self, document: SessionDocumentId, command: TabCommand) {
        let tab_action = match command {
            TabCommand::Close => Some(TabAction::Close(document)),
            TabCommand::CloseOthers => Some(TabAction::CloseOthers(document)),
            TabCommand::CloseToRight => Some(TabAction::CloseToRight(document)),
            TabCommand::CloseSaved => Some(TabAction::CloseSaved),
            TabCommand::CloseAll => Some(TabAction::CloseAll),
            _ => None,
        };
        if let Some(tab_action) = tab_action {
            let geometry = self.tab_frame().geometry;
            if let Err(error) = self.view.tab_action(tab_action, &geometry) {
                self.view.set_notice(error.to_string());
            }
            self.sync_file_ui();
            self.apply(Damage { full: true, status: true, ..Default::default() });
            return;
        }
        let path = self.view.tab_path(document);
        match command {
            TabCommand::CopyPath => {
                let Some(path) = path else { return };
                let notice = if self.opts.hidden {
                    "Clipboard is disabled in hidden tests".to_owned()
                } else {
                    use kwil_view_model::Clipboard;
                    let hwnd = self.gfx.as_ref().map_or(0, |gfx| gfx.hwnd);
                    match kwil_view_model::ClipboardData::text(path.to_string_lossy().as_bytes())
                        .and_then(|data| clipboard::SystemClipboard(hwnd).set(data))
                    {
                        Ok(()) => format!("Copied {}", path.display()),
                        Err(error) => format!("Copy path: {error}"),
                    }
                };
                let damage = self.view.set_notice(notice);
                self.apply(damage);
            }
            TabCommand::Reveal => {
                let Some(path) = path else { return };
                if !self.opts.hidden
                    && let Err(error) = reveal(&path)
                {
                    let damage = self.view.set_notice(format!("Show in file manager: {error}"));
                    self.apply(damage);
                }
            }
            TabCommand::Save | TabCommand::Reload | TabCommand::CompareSaved => {
                // These act on the active tab, like their palette commands.
                if self.view.active_id() != document {
                    let geometry = self.tab_frame().geometry;
                    let _ = self.view.tab_action(TabAction::Activate(document), &geometry);
                    self.sync_file_ui();
                    self.apply(Damage { full: true, status: true, ..Default::default() });
                }
                let id = match command {
                    TabCommand::Save => "file.save",
                    TabCommand::Reload => "file.reload",
                    _ => "compare.saved",
                };
                self.palette_action(kwil_core_commands::palette::PaletteAction::Command(id));
            }
            _ => {}
        }
    }
    pub(super) fn context_mouse(&mut self) -> bool {
        if !self.context.is_open() {
            return false;
        }
        let surface = Some((self.size.0, self.size.1, self.ui.scale.to_bits()));
        if self.context.surface != surface {
            self.close_context();
            return true;
        }
        if self.context.up.is_some_and(|s| s.contains(self.pointer.0, self.pointer.1)) {
            self.context_scroll_by(-3);
            return true;
        }
        if self.context.down.is_some_and(|s| s.contains(self.pointer.0, self.pointer.1)) {
            self.context_scroll_by(3);
            return true;
        }
        let hit = self.context.rows.iter().find(|(_, r)| r.contains(self.pointer)).map(|(index, _)| *index);
        if let Some(index) = hit {
            if self.context.items.get(index).is_some_and(|item| item.enabled) {
                self.context_activate(index);
            }
        } else {
            self.close_context();
        }
        true
    }
    pub(super) fn context_track(&mut self) {
        if !self.context.is_open() {
            return;
        }
        let surface = Some((self.size.0, self.size.1, self.ui.scale.to_bits()));
        if self.context.surface != surface {
            return;
        }
        let hover = self
            .context
            .rows
            .iter()
            .find(|(_, r)| r.contains(self.pointer))
            .map(|(index, _)| *index)
            .filter(|index| self.context.items.get(*index).is_some_and(|item| item.enabled));
        if hover != self.context.selected {
            self.context.selected = hover;
            self.menu_dirty = true;
            self.request_frame();
        }
    }
    fn context_scroll_by(&mut self, delta: i64) {
        let next = if delta < 0 {
            self.context.scroll.saturating_sub(delta.unsigned_abs() as usize)
        } else {
            self.context.scroll.saturating_add(delta as usize).min(self.context.max_scroll)
        };
        if next != self.context.scroll {
            self.context.scroll = next;
            self.context.reveal = false;
            self.menu_dirty = true;
            self.request_frame();
        }
    }
    pub(super) fn context_wheel(&mut self, steps: i64) -> bool {
        if !self.context.is_open() {
            return false;
        }
        if steps != 0 {
            self.context_scroll_by(steps);
        }
        true
    }
    pub(super) fn context_key(&mut self, event: &HostKey<'_>) -> bool {
        if !self.context.is_open() {
            return false;
        }
        match event.logical_key {
            Key::Named(NamedKey::Escape) => self.close_context(),
            Key::Named(NamedKey::ArrowDown) => {
                self.context.selected = step_enabled(&self.context.items, self.context.selected, true);
                self.context.reveal = true;
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.context.selected = step_enabled(&self.context.items, self.context.selected, false);
                self.context.reveal = true;
            }
            Key::Named(NamedKey::Home) => {
                self.context.selected = step_enabled(&self.context.items, None, true);
                self.context.reveal = true;
            }
            Key::Named(NamedKey::End) => {
                self.context.selected = step_enabled(&self.context.items, None, false);
                self.context.reveal = true;
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if let Some(index) = self.context.selected {
                    self.context_activate(index);
                }
            }
            _ => {}
        }
        self.menu_dirty = true;
        self.request_frame();
        true
    }
}
#[cfg(windows)]
const REVEAL_LABEL: &str = "Show in File Explorer";
#[cfg(target_os = "macos")]
const REVEAL_LABEL: &str = "Reveal in Finder";
#[cfg(not(any(windows, target_os = "macos")))]
const REVEAL_LABEL: &str = "Open Containing Folder";

/// Shows the file selected in the system's file manager.
fn reveal(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("explorer.exe");
        // explorer parses "/select," and the quoted path as one argument.
        command.raw_arg(format!("/select,\"{}\"", path.display()));
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg("-R").arg(path);
        command
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(path.parent().unwrap_or(path));
        command
    };
    // The file manager outlives this call. Reap the launcher off the UI thread
    // so it never lingers as a zombie on Unix.
    let mut child = command.spawn()?;
    std::thread::Builder::new().name("kwil-reveal".into()).spawn(move || {
        let _ = child.wait();
    })?;
    Ok(())
}

/// Menu width: genuinely screen-specific, so it stays a named constant here.
const WIDTH_DIP: f64 = 280.0;

pub(super) fn draw(
    context: &mut Context,
    labels: &std::collections::HashMap<&'static str, String>,
    pixels: &mut [u32],
    size: (usize, usize),
    font: &mut font::UiFont,
    ui: &chrome::Metrics,
    theme: &kwil_core_commands::theme::Theme,
) -> Option<Rect> {
    if !context.is_open() {
        return None;
    }
    let colors = desktop::Colors::new(theme);
    let sizes = desktop::Sizes::new(ui);
    // Rows sit `xs` inside the popup frame, like the menu bar's dropdown.
    let (row, frame, pad) = (sizes.menu_item, sizes.xs, sizes.sm);
    let edge = sizes.check.min(row);
    let keys = |item: &Item| item.command().and_then(|command| labels.get(command));
    let content = context
        .items
        .iter()
        .map(|item| {
            let caps = keys(item).map_or(0, |keys| sizes.xl + desktop::keycaps_width(font, keys, &sizes, usize::MAX));
            font.width(&item.label) + caps
        })
        .max()
        .unwrap_or(0);
    let width = (2 * frame + edge + 3 * pad + content + pad).max(ui.dip(WIDTH_DIP)).min(size.0);
    let groups = context.items.iter().skip(1).filter(|item| item.group).count();
    let full = context.items.len() * row + 2 * frame;
    let overflow = full + groups * ui.separator > size.1;
    // A list that has to scroll keeps uniform rows and drops the separators.
    let separator = if overflow { 0 } else { ui.separator };
    let full = full + groups * separator;
    let arrow = if overflow { ui.dip(chrome::tok::LG) } else { 0 };
    let height = full.min(size.1);
    let visible = height.saturating_sub(2 * frame + 2 * arrow).checked_div(row).unwrap_or(0);
    let max_scroll = context.items.len().saturating_sub(visible);
    if std::mem::take(&mut context.reveal)
        && let Some(selected) = context.selected
        && visible > 0
    {
        context.scroll = desktop::reveal(context.scroll, selected, visible, context.items.len());
    }
    context.scroll = context.scroll.min(max_scroll);
    context.max_scroll = max_scroll;
    let area = Rect {
        x: context.anchor.0.min(size.0.saturating_sub(width)),
        y: context.anchor.1.min(size.1.saturating_sub(height)),
        w: width,
        h: height,
    };
    desktop::popup(pixels, size.0, area, &colors, &sizes);
    context.rows.clear();
    let inner_w = width.saturating_sub(2 * frame);
    let bottom = area.y + area.h.saturating_sub(frame + arrow);
    let mut y = area.y + frame + arrow;
    let mut last = context.scroll;
    for (index, item) in context.items.iter().enumerate().skip(context.scroll) {
        if item.group && index > 0 && separator > 0 {
            let line =
                Rect { x: area.x + frame + pad, y: y + separator / 2, w: inner_w.saturating_sub(2 * pad), h: ui.line };
            Canvas::new(pixels, size.0).fill(line, chrome::mix(colors.surface, colors.border, 0xc0));
            y += separator;
        }
        if y + row > bottom {
            break;
        }
        let rect = Rect { x: area.x + frame, y, w: inner_w, h: row };
        let chosen = context.selected == Some(index) && item.enabled;
        desktop::row(pixels, size.0, rect, desktop::RowState::new(chosen, false), &colors, &sizes);
        let color = if item.enabled { colors.fg } else { colors.disabled };
        if let Some(icon) = item.icon {
            let center = ((rect.x + pad + edge / 2) as f32, (rect.y + rect.h / 2) as f32);
            icons::draw(pixels, size.0, icon, center, edge, color);
        }
        let mut text_rect = Rect { x: rect.x + edge + 2 * pad, w: rect.w.saturating_sub(edge + 2 * pad), ..rect };
        if let Some(keys) = keys(item) {
            // The same keycaps as the menu bar: a disabled item dims them.
            let fill = if item.enabled { colors.control } else { colors.surface };
            let caps = desktop::Colors { fg: color, control: fill, ..colors };
            let caps_w = desktop::keycaps_width(font, keys, &sizes, rect.w / 2);
            let at = Rect { x: (rect.x + rect.w).saturating_sub(pad + caps_w), w: caps_w, ..rect };
            desktop::keycaps(pixels, size.0, font, at, at.x, keys, &caps, &sizes);
            text_rect.w = at.x.saturating_sub(text_rect.x);
        }
        desktop::label(pixels, size.0, font, desktop::inset(text_rect, pad / 2), &item.label, color);
        context.rows.push((index, rect));
        last = index;
        y += row;
    }
    if arrow > 0 {
        let strip = |sy| TabArea { x: area.x + frame, y: sy, width: inner_w, height: arrow };
        context.up = (context.scroll > 0).then(|| strip(area.y + frame));
        context.down = (last + 1 < context.items.len()).then(|| strip(bottom));
        for (s, up) in [(context.up, true), (context.down, false)] {
            if let Some(s) = s {
                let (cx, cy) = (s.x as f32 + s.width as f32 / 2.0, s.y as f32 + s.height as f32 / 2.0);
                icons::draw(
                    pixels,
                    size.0,
                    if up { icons::Icon::Up } else { icons::Icon::Down },
                    (cx, cy),
                    ui.dip(chrome::tok::MD),
                    colors.muted,
                );
            }
        }
    } else {
        context.up = None;
        context.down = None;
    }
    context.surface = Some((size.0, size.1, ui.scale.to_bits()));
    Some(area)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dropdown and the context menu are one popup: the same frame, the
    /// same inset, the same item height and the same selected-row colour. It
    /// draws both, so a menu that drifts from the shared row or popup fails.
    #[test]
    #[cfg(windows)]
    fn dropdown_and_context_menu_share_one_popup_row_height_and_selected_colour() {
        let (app, _events) = crate::search_ui::host_dispatch_tests::host("x");
        let source = (app.view.active_id(), 0, 0);
        let theme = theme_ui::chrome();
        let mut font = font::UiFont::load(15.0).expect("Windows chrome face");
        let c = desktop::Colors::new(&theme);
        for scale in [1.0, 1.25, 2.0] {
            let m = chrome::Metrics::new(scale);
            let s = desktop::Sizes::new(&m);
            let (w, h) = (m.dip(800.0), m.dip(800.0));
            let edit = menu::title_for('e').unwrap();
            let mut bar = menu::MenuBar::default();
            bar.refresh_labels(kwil_core_commands::Preset::VsCode, &[], kwil_core_commands::Mode::Insert);
            bar.state = menu::State::Open { menu: edit, item: Some(1), keyboard: false };
            let available = menu::Available { editor: true, undo: true, redo: true, ..Default::default() };
            let title = kwil_view_model::TabArea { x: m.dip(60.0), y: 0, width: m.dip(60.0), height: m.menu };
            let list = menu::dropdown(edit, title, (w, h), &m, &mut font, &bar.labels, 0);
            let mut dropdown_pixels = vec![c.backdrop; w * h];
            menu::draw_dropdown(&bar, &list, &available, &mut dropdown_pixels, w, &mut font, &theme, &m);
            let mut context = Context {
                source: Some(source),
                anchor: (m.dip(300.0), m.dip(100.0)),
                selected: Some(1),
                items: (0..4)
                    .map(|i| Item {
                        label: format!("Item {i}"),
                        action: Action::Command("edit.undo"),
                        enabled: true,
                        icon: Some(icons::Icon::Undo),
                        group: false,
                    })
                    .collect(),
                ..Default::default()
            };
            let mut context_pixels = vec![c.backdrop; w * h];
            let area = draw(&mut context, &bar.labels, &mut context_pixels, (w, h), &mut font, &m, &theme).unwrap();
            assert!(list.rows.len() > 2 && context.rows.len() == 4, "both menus laid out rows at {scale}");
            for row in list.rows.iter().map(|(_, row)| row).chain(context.rows.iter().map(|(_, row)| row)) {
                assert_eq!(row.h, s.menu_item, "item height at {scale}");
            }
            // A pixel at the right end of a row, clear of text, keycaps and indicator.
            let sample = |pixels: &[u32], row: Rect| pixels[(row.y + row.h / 2) * w + row.x + row.w - 2];
            let row_of = |index: usize| list.rows.iter().find(|(i, _)| *i == index).unwrap().1;
            assert_eq!(sample(&dropdown_pixels, row_of(1)), c.selected, "dropdown selected row at {scale}");
            assert_eq!(sample(&context_pixels, context.rows[1].1), c.selected, "context selected row at {scale}");
            assert_eq!(sample(&dropdown_pixels, row_of(0)), c.surface, "dropdown plain row at {scale}");
            assert_eq!(sample(&context_pixels, context.rows[0].1), c.surface, "context plain row at {scale}");
            // One frame: a hairline border in the border role, rows inset by the same step.
            let top = |pixels: &[u32], area: Rect| pixels[area.y * w + area.x + area.w / 2];
            assert_eq!(top(&dropdown_pixels, list.area), c.border, "dropdown frame at {scale}");
            assert_eq!(top(&context_pixels, area), c.border, "context frame at {scale}");
            assert_eq!(row_of(1).x - list.area.x, context.rows[1].1.x - area.x, "row inset at {scale}");
            assert_eq!(row_of(1).x - list.area.x, s.xs, "the inset is the xs step at {scale}");
        }
    }

    #[test]
    fn right_click_on_a_tab_opens_the_tab_menu_and_acts_on_that_tab() {
        let (mut app, _events) = crate::search_ui::host_dispatch_tests::host("first");
        let first = app.view.active_id();
        let second = app.view.open(View::new(None)).unwrap();
        app.view.open(View::new(None)).unwrap();
        let frame = app.tab_frame();
        let slot = frame.geometry.slots.iter().find(|slot| slot.document == second).unwrap().clone();
        app.chrome_frame = Some(frame);
        app.pointer = (slot.area.x + 2, slot.area.y + slot.area.height / 2);
        app.open_context();
        assert_eq!(app.context.tab, Some(second));
        let labels: Vec<_> = app.context.items.iter().map(|item| (item.label.as_str(), item.enabled)).collect();
        assert_eq!(
            labels,
            [
                ("Close", true),
                ("Close Others", true),
                ("Close to the Right", true),
                ("Close Saved", true),
                ("Close All", true),
                ("Save", false),
                ("Reload from Disk", false),
                ("Compare with Saved", false),
                ("Copy Path", false),
                (REVEAL_LABEL, false),
            ],
            "an untitled, unsaved-free tab: file actions are disabled"
        );
        let others = app.context.items.iter().position(|item| item.label == "Close Others").unwrap();
        app.context_activate(others);
        assert!(!app.context.is_open());
        // The first tab has unsaved text: Kwil asks before closing it.
        assert!(app.view.close_pending(), "unsaved tabs are never closed silently");
        assert!(tabs::ids(&app.view).contains(&first));
        app.view.cancel_file_prompt();
        app.view.discard_pending_close().ok();
        // A clean tab to the right closes at once.
        let third = *tabs::ids(&app.view).last().unwrap();
        app.open_tab_context(second);
        let right = app.context.items.iter().position(|item| item.label == "Close to the Right").unwrap();
        app.context_activate(right);
        assert!(!tabs::ids(&app.view).contains(&third), "{:?}", tabs::ids(&app.view));
        assert!(tabs::ids(&app.view).contains(&second));
    }

    #[test]
    fn tab_context_icons_are_distinct_and_keys_skip_disabled_with_home_end() {
        let (mut app, _events) = crate::search_ui::host_dispatch_tests::host("first");
        let first = app.view.active_id();
        app.open_tab_context(first);
        let icons: Vec<_> = app.context.items.iter().filter_map(|item| item.icon).collect();
        for (i, a) in icons.iter().enumerate() {
            for b in &icons[i + 1..] {
                assert_ne!(a, b, "an icon stands for one action");
            }
        }
        let groups: Vec<_> = app.context.items.iter().filter(|item| item.group).map(|item| &*item.label).collect();
        assert_eq!(groups, ["Save", "Copy Path"], "closing, the file and its place are separate groups");
        // Only Close (0), Close All (4), and Save (5, dirty) are enabled on a single dirty untitled tab.
        assert_eq!(app.context.selected, None, "opening with the pointer highlights nothing");
        app.context_select_first();
        assert_eq!(app.context.selected, Some(0), "opening with the keyboard highlights the first item");
        app.context.selected = None;
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::ArrowDown), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(0));
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::ArrowDown), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(4), "ArrowDown skips disabled Close Others/Right/Saved");
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::ArrowDown), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(5), "ArrowDown moves to enabled Save");
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::ArrowDown), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(0), "ArrowDown wraps to first enabled");
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::End), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(5), "End jumps to last enabled");
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::Home), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(0), "Home jumps to first enabled");
        app.context_key(&HostKey { logical_key: Key::Named(NamedKey::ArrowUp), text: None, repeat: false });
        assert_eq!(app.context.selected, Some(5), "ArrowUp wraps to last enabled");
    }
}
