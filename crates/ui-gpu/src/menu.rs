//! Menu bar. Every item is a registry command dispatched through the same
//! path as its key binding or palette entry; labels show the user's actual
//! keymap. Alt or F10 focuses the bar, arrows/Enter/Escape navigate, and a
//! click outside dismisses it. Drawing is damage-only like the palette card.
use super::*;
use crate::canvas::Canvas;
use chrome::{Hover, Metrics, tok};
use kwil_core_commands::{Binding, Context, KeyChord, Keymap, Mode, Preset, Resolution};
use kwil_view_model::TabArea;
use std::collections::HashMap;

/// Frontend-local action: shows the version in the status bar.
pub(super) const ABOUT: &str = "kwil.about";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// Label with `&` before its mnemonic, and a command id.
    Item(&'static str, &'static str),
    Separator,
}

pub(super) struct Menu {
    pub title: &'static str,
    pub entries: &'static [Entry],
}

use Entry::{Item, Separator};
pub(super) const MENUS: &[Menu] = &[
    Menu {
        title: "&File",
        entries: &[
            Item("&New File", "file.new"),
            Item("&Open File\u{2026}", "file.open"),
            Item("Open &Folder\u{2026}", "file.openFolder"),
            Item("Open &Recent\u{2026}", "file.recent"),
            Item("Reo&pen Closed Tab", "file.reopenClosed"),
            Separator,
            Item("&Save", "file.save"),
            Item("Save &As\u{2026}", "file.saveAs"),
            Item("Save A&ll", "file.saveAll"),
            Item("Reload from Dis&k", "file.reload"),
            Separator,
            Item("&Close Tab", "file.close"),
            Item("Clos&e All Tabs", "file.closeAll"),
            Item("Close Fol&der", "file.closeFolder"),
            Separator,
            Item("Se&ttings", "view.settings"),
            Item("E&xit", "file.quit"),
        ],
    },
    Menu {
        title: "&Edit",
        entries: &[
            Item("&Undo", "edit.undo"),
            Item("&Redo", "edit.redo"),
            Separator,
            Item("Cu&t", "edit.cut"),
            Item("&Copy", "edit.copy"),
            Item("&Paste", "edit.paste"),
            Item("Select &All", "edit.selectAll"),
            Separator,
            Item("&Duplicate Line", "edit.duplicateLine"),
            Item("De&lete Line", "edit.deleteLine"),
            Item("&Move Line Up", "edit.moveLineUp"),
            Item("Move Line Do&wn", "edit.moveLineDown"),
            Separator,
            Item("Add &Next Occurrence", "edit.selectNextMatch"),
            Item("Add Cursor A&bove", "edit.addCursorAbove"),
            Item("Add Cursor B&elow", "edit.addCursorBelow"),
            Item("Select All Matc&hes", "edit.selectAllMatches"),
        ],
    },
    Menu {
        title: "&Search",
        entries: &[
            Item("&Find\u{2026}", "search.find"),
            Item("Find &Next", "search.findNext"),
            Item("Find &Previous", "search.findPrevious"),
            Item("&Replace\u{2026}", "search.replace"),
            Separator,
            Item("Find &in Files\u{2026}", "search.findInFiles"),
            Item("R&eplace in Files\u{2026}", "search.replaceInFiles"),
            Separator,
            Item("Go to Fi&le\u{2026}", "view.fileFinder"),
            Item("&Go to Line\u{2026}", "navigation.goToLine"),
            Item("Go to Matching &Bracket", "navigation.matchBracket"),
        ],
    },
    Menu {
        title: "&View",
        entries: &[
            Item("&Command Palette\u{2026}", "view.commandPalette"),
            Separator,
            Item("&Word Wrap", "view.toggleWordWrap"),
            Item("Show White&space", "view.toggleWhitespace"),
            Item("&Folder List", "view.toggleFolderList"),
            Separator,
            Item("Zoom &In", "view.zoomIn"),
            Item("Zoom &Out", "view.zoomOut"),
            Item("&Reset Zoom", "view.zoomReset"),
            Separator,
            Item("Markdown &Text", "view.markdownText"),
            Item("Markdown &Preview", "view.markdownPreview"),
            Item("Markdown Sp&lit", "view.markdownSplit"),
            Separator,
            Item("&Hex View", "view.toggleHex"),
            Item("Them&e\u{2026}", "theme.select"),
            Item("Indent &Guides", "view.toggleIndentGuides"),
        ],
    },
    Menu {
        title: "F&ormat",
        entries: &[
            Item("Toggle Line Co&mment", "edit.toggleComment"),
            Item("&Indent", "edit.indent"),
            Item("&Outdent", "edit.outdent"),
            Separator,
            Item("&Format Document", "edit.formatDocument"),
            Item("Format &Selection", "edit.formatSelection"),
            Item("Trim Trailing &Whitespace", "edit.trimTrailingWhitespace"),
            Separator,
            Item("&Language\u{2026}", "file.setType"),
            Item("&Encoding\u{2026}", "file.setEncoding"),
            Item("Line E&ndings\u{2026}", "file.setLineEnding"),
            Separator,
            Item("Sort Lines &Ascending", "edit.sortLinesAscending"),
            Item("Sort Lines &Descending", "edit.sortLinesDescending"),
            Item("&Upper Case", "edit.upperCase"),
            Item("Lower &Case", "edit.lowerCase"),
            Item("&Title Case", "edit.titleCase"),
        ],
    },
    Menu {
        title: "&Tools",
        entries: &[
            Item("&Compare Files\u{2026}", "compare.files"),
            Item("Compare with &Saved", "compare.saved"),
            Separator,
            Item("&Follow Log", "log.toggleFollow"),
            Item("Filter &Log\u{2026}", "log.filter"),
            Separator,
            Item("Open as &Hex\u{2026}", "file.openHex"),
            Item("Save &Uncompressed As\u{2026}", "file.saveUncompressedAs"),
            Separator,
            Item("Open Settings F&ile", "view.settingsFile"),
        ],
    },
    Menu {
        title: "&Help",
        entries: &[
            Item("Show All &Commands\u{2026}", "view.commandPalette"),
            Item("Check for &Updates", "update.check"),
            Separator,
            Item("&About Kwil", ABOUT),
        ],
    },
];

pub(super) fn text(label: &str) -> String {
    label.replace('&', "")
}

/// Mnemonic character (lowercase) and its index in the display text.
pub(super) fn mnemonic(label: &str) -> Option<(char, usize)> {
    let at = label.find('&')?;
    let c = label[at + 1..].chars().next()?;
    Some((c.to_ascii_lowercase(), label[..at].chars().count()))
}

pub(super) fn title_for(c: char) -> Option<usize> {
    let c = c.to_ascii_lowercase();
    MENUS.iter().position(|menu| mnemonic(menu.title).is_some_and(|(m, _)| m == c))
}

/// What Alt+letter does, open menu or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AltLetter {
    /// The keymap binds or explicitly unbinds the chord; it runs as a shortcut.
    Keymap,
    Open(usize),
    Nothing,
}

pub(super) fn alt_letter(keymap_owns: bool, c: char) -> AltLetter {
    if keymap_owns { AltLetter::Keymap } else { title_for(c).map_or(AltLetter::Nothing, AltLetter::Open) }
}

/// Snapshot of what the GUI can run right now.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Available {
    pub editor: bool,
    pub markdown: bool,
    pub log: bool,
    pub selection: bool,
    pub palette: bool,
    pub settings: bool,
    pub recent: bool,
    pub closed: bool,
    pub dirty: bool,
    /// A folder is open, and its list is shown.
    pub folder: bool,
    pub folder_list: bool,
    /// The fixed search worker and current Editor snapshot are available.
    pub search: bool,
    pub zoom_in: bool,
    pub zoom_out: bool,
    pub zoom_reset: bool,
    /// The active tab has a file on disk.
    pub path: bool,
    /// The active tab was read from a compressed file.
    pub compressed: bool,
    pub wrap: bool,
    pub whitespace: bool,
    pub guides: bool,
    pub hex: bool,
    pub following: bool,
    pub undo: bool,
    pub redo: bool,
    pub markdown_mode: Option<markdown_ui::Mode>,
}

pub(super) fn enabled(available: &Available, command: &str) -> bool {
    match command {
        "view.logFilters" | "log.toggleFollow" | "log.filter" => available.log,
        "view.toggleMarkdown" | "view.markdownText" | "view.markdownPreview" | "view.markdownSplit" => {
            available.markdown
        }
        command if command.starts_with("search.") => available.search,
        "edit.undo" => available.editor && available.undo,
        "edit.redo" => available.editor && available.redo,
        "edit.cut" | "edit.copy" | "edit.formatSelection" => available.editor && available.selection,
        "file.reload" | "compare.saved" => available.editor && available.path,
        "file.saveUncompressedAs" => available.editor && available.compressed,
        "compare.files" | "file.setType" | "file.setEncoding" | "file.setLineEnding" => available.editor,
        "file.recent" => available.recent,
        "file.reopenClosed" => available.closed,
        "file.saveAll" => available.dirty,
        "file.closeFolder" => available.folder,
        "view.toggleFolderList" => available.folder && available.settings,
        "view.settings"
        | "view.settingsFile"
        | "view.toggleWordWrap"
        | "view.toggleWhitespace"
        | "view.toggleIndentGuides" => available.settings,
        "navigation.goToLine" => true,
        "view.commandPalette" | "view.fileFinder" | "theme.select" => available.palette,
        "view.zoomIn" => available.zoom_in,
        "view.zoomOut" => available.zoom_out,
        "view.zoomReset" => available.zoom_reset,
        command if command.starts_with("edit.") || command.starts_with("navigation.") => available.editor,
        _ => true,
    }
}

/// On/off state of an item that toggles something; None for plain actions.
pub(super) fn checked(available: &Available, command: &str) -> Option<bool> {
    let mode = |mode| available.markdown && available.markdown_mode == Some(mode);
    Some(match command {
        "view.toggleWordWrap" => available.wrap,
        "view.toggleWhitespace" => available.whitespace,
        "view.toggleFolderList" => available.folder_list,
        "view.toggleIndentGuides" => available.guides,
        "view.toggleHex" => available.hex,
        "view.markdownText" => mode(markdown_ui::Mode::Text),
        "view.markdownPreview" => mode(markdown_ui::Mode::Preview),
        "view.markdownSplit" => mode(markdown_ui::Mode::Split),
        "log.toggleFollow" => available.following,
        _ => return None,
    })
}

/// Room for the check marks, reserved for every row of a menu that has one.
fn check_width(menu: usize, m: &Metrics) -> usize {
    let toggles = |entry: &Entry| matches!(entry, Item(_, id) if checked(&Available::default(), id).is_some());
    if MENUS[menu].entries.iter().any(toggles) { m.dip(tok::XL) } else { 0 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum State {
    #[default]
    Closed,
    /// Keyboard focus on a title without an open list (after Alt or F10).
    Bar(usize),
    Open {
        menu: usize,
        item: Option<usize>,
        keyboard: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuKey {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Enter,
    Escape,
    Char(char),
}

fn step(entries: &[Entry], from: Option<usize>, forward: bool, enabled: &dyn Fn(&str) -> bool) -> Option<usize> {
    let count = entries.len();
    let usable = |i: usize| matches!(entries[i], Item(_, command) if enabled(command));
    let start = match (from, forward) {
        (Some(i), true) => i + 1,
        (Some(i), false) => i + count - 1,
        (None, true) => 0,
        (None, false) => count - 1,
    };
    (0..count).map(|k| if forward { (start + k) % count } else { (start + count - k) % count }).find(|&i| usable(i))
}

impl State {
    pub fn is_open(self) -> bool {
        self != State::Closed
    }
    pub fn menu(self) -> Option<usize> {
        match self {
            State::Closed => None,
            State::Bar(menu) | State::Open { menu, .. } => Some(menu),
        }
    }
    /// Open `menu` from the keyboard with its first usable item highlighted.
    pub fn open(menu: usize, enabled: &dyn Fn(&str) -> bool) -> State {
        State::Open { menu, item: step(MENUS[menu].entries, None, true, enabled), keyboard: true }
    }
    /// Returns the next state and, for an activation, the command to run.
    pub fn key(self, key: MenuKey, enabled: &dyn Fn(&str) -> bool) -> (State, Option<&'static str>) {
        let count = MENUS.len();
        match self {
            State::Closed => (self, None),
            State::Bar(menu) => match key {
                MenuKey::Left => (State::Bar((menu + count - 1) % count), None),
                MenuKey::Right => (State::Bar((menu + 1) % count), None),
                MenuKey::Home => (State::Bar(0), None),
                MenuKey::End => (State::Bar(count - 1), None),
                MenuKey::Down | MenuKey::Enter => (State::open(menu, enabled), None),
                MenuKey::Up => {
                    (State::Open { menu, item: step(MENUS[menu].entries, None, false, enabled), keyboard: true }, None)
                }
                MenuKey::Escape => (State::Closed, None),
                MenuKey::Char(c) => (title_for(c).map_or(self, |menu| State::open(menu, enabled)), None),
            },
            State::Open { menu, item, keyboard } => {
                let entries = MENUS[menu].entries;
                let at = |item| State::Open { menu, item, keyboard: true };
                match key {
                    MenuKey::Down => (at(step(entries, item, true, enabled)), None),
                    MenuKey::Up => (at(step(entries, item, false, enabled)), None),
                    MenuKey::Home => (at(step(entries, None, true, enabled)), None),
                    MenuKey::End => (at(step(entries, None, false, enabled)), None),
                    MenuKey::Left => (State::open((menu + count - 1) % count, enabled), None),
                    MenuKey::Right => (State::open((menu + 1) % count, enabled), None),
                    MenuKey::Enter => match item.map(|i| entries[i]) {
                        Some(Item(_, command)) if enabled(command) => (State::Closed, Some(command)),
                        _ => (self, None),
                    },
                    MenuKey::Escape => (if keyboard { State::Bar(menu) } else { State::Closed }, None),
                    MenuKey::Char(c) => {
                        let c = c.to_ascii_lowercase();
                        let hit = entries.iter().find_map(|entry| match entry {
                            Item(label, command) if mnemonic(label).is_some_and(|(m, _)| m == c) => Some(*command),
                            _ => None,
                        });
                        match hit {
                            Some(command) if enabled(command) => (State::Closed, Some(command)),
                            _ => (self, None),
                        }
                    }
                }
            }
        }
    }
}

/// The user's keymap, for shortcut labels and for leaving bound Alt chords
/// to their commands. Rebuilt only when the keymap settings change.
#[derive(Default)]
pub(super) struct Keys {
    source: Option<(Preset, Vec<Binding>)>,
    keymap: Option<Keymap>,
}

impl Keys {
    fn keymap(&mut self, preset: Preset, bindings: &[Binding]) -> Option<&Keymap> {
        if self.source.as_ref().is_none_or(|(p, b)| *p != preset || b != bindings) {
            self.source = Some((preset, bindings.to_vec()));
            self.keymap = Keymap::preset(preset).and_then(|keymap| keymap.with_overrides(bindings)).ok();
        }
        self.keymap.as_ref()
    }

    /// Whether the keymap (including an explicit unbind) owns `chord`.
    pub fn owns(&mut self, preset: Preset, bindings: &[Binding], mode: Mode, chord: KeyChord) -> bool {
        let Some(keymap) = self.keymap(preset, bindings) else { return true };
        match keymap.resolve(&[chord], Context::Editor, mode) {
            Resolution::Command(_) | Resolution::Pending => true,
            Resolution::Unbound => keymap.explicitly_unbound(&[chord], Context::Editor, mode),
        }
    }

    /// Shortcut labels for all commands, shared by menus and the palette.
    pub fn labels(&mut self, preset: Preset, bindings: &[Binding], mode: Mode) -> HashMap<&'static str, String> {
        let mut labels = HashMap::new();
        let Some(keymap) = self.keymap(preset, bindings) else { return labels };
        for command in kwil_core_commands::COMMANDS {
            if let Some(binding) = keymap.command_binding(command.id, Context::Editor, mode) {
                labels.insert(command.id, pretty(&binding.keys));
            }
        }
        labels
    }
}

/// "ctrl+shift+p" → "Ctrl+Shift+P"; chords are separated by a space.
pub(super) fn pretty(keys: &str) -> String {
    keys.split_whitespace()
        .map(|chord| {
            chord
                .split('+')
                .filter(|part| !part.is_empty())
                .map(|part| match part.to_ascii_lowercase().as_str() {
                    "ctrl" | "control" => "Ctrl".to_owned(),
                    "shift" => "Shift".to_owned(),
                    "alt" | "option" => "Alt".to_owned(),
                    "cmd" | "super" | "meta" | "win" => {
                        (if cfg!(target_os = "macos") { "Cmd" } else { "Win" }).to_owned()
                    }
                    "plus" => "+".to_owned(),
                    "escape" | "esc" => "Esc".to_owned(),
                    "pageup" | "pgup" => "PgUp".to_owned(),
                    "pagedown" | "pgdn" => "PgDn".to_owned(),
                    "delete" => "Del".to_owned(),
                    other => {
                        let mut chars = other.chars();
                        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
                    }
                })
                .collect::<Vec<_>>()
                .join("+")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Menu bar state plus the geometry it was last drawn with, so hits always
/// match the pixels on screen.
#[derive(Default)]
pub(super) struct MenuBar {
    pub toolbar: Vec<Tool>,
    pub toolbar_surface: Option<(usize, usize, u64)>,
    pub toolbar_hover: Option<&'static str>,
    pub state: State,
    /// Mnemonic underlines, shown while navigating with the keyboard.
    pub cues: bool,
    pub alt_tap: bool,
    pub keys: Keys,
    pub labels: HashMap<&'static str, String>,
    pub titles: Vec<TabArea>,
    pub dropdown: Option<Dropdown>,
    /// First visible entry of a list taller than the window.
    pub scroll: usize,
    /// Keyboard moved the highlight; the next paint scrolls it into view.
    pub reveal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tool {
    pub rect: Rect,
    pub icon: icons::Icon,
    pub command: &'static str,
    pub enabled: bool,
    pub selected: bool,
    pub label: Option<&'static str>,
}
pub(super) fn toolbar(area: TabArea, titles: &[TabArea], m: &Metrics, available: &Available) -> Vec<Tool> {
    let first = titles.last().map_or(area.x, |r| r.x + r.width).saturating_add(m.xxl);
    let width = m.dip(tok::MENU_BAR);
    let group_gap = m.dip(9.0);
    let mut end = area.x + area.width;
    let mut tools = Vec::with_capacity(7);
    for (icon, command, sep_after) in [
        (icons::Icon::Settings, "view.settings", true),
        (icons::Icon::Search, "search.find", false),
        (icons::Icon::GoTo, "navigation.goToLine", true),
        (icons::Icon::Redo, "edit.redo", false),
        (icons::Icon::Undo, "edit.undo", true),
        (icons::Icon::Save, "file.save", false),
        (icons::Icon::Open, "file.open", false),
    ] {
        if end.saturating_sub(first) < width {
            break;
        }
        end -= width;
        tools.push(Tool {
            rect: Rect { x: end, y: area.y, w: width, h: area.height },
            icon,
            command,
            enabled: enabled(available, command),
            selected: false,
            label: None,
        });
        if sep_after {
            end = end.saturating_sub(group_gap);
        }
    }
    tools
}

/// The + button after the last tab, described like a toolbar button so it gets
/// the same tooltip with its shortcut.
pub(super) fn new_tab_tool(area: TabArea) -> Option<Tool> {
    (area.width > 0).then(|| Tool {
        rect: tabs::rect(area),
        icon: icons::Icon::Plus,
        command: "file.new",
        enabled: true,
        selected: false,
        label: None,
    })
}

/// Markdown mode buttons: room needed for text labels, and one labelled button.
const LABELLED_TOOLS_DIP: f64 = 260.0;
const LABELLED_TOOL_DIP: f64 = 84.0;

pub(super) fn markdown_tools(
    tools: &mut Vec<Tool>,
    area: TabArea,
    titles: &[TabArea],
    m: &Metrics,
    mode: markdown_ui::Mode,
) {
    let start = titles.last().map_or(area.x, |r| r.x + r.width).saturating_add(m.xxl);
    let end = tools.iter().map(|tool| tool.rect.x).min().unwrap_or(area.x + area.width).saturating_sub(m.xxl);
    let available = end.saturating_sub(start);
    let labels = available >= m.dip(LABELLED_TOOLS_DIP);
    let width = if labels { m.dip(LABELLED_TOOL_DIP) } else { m.dip(tok::MENU_BAR) };
    if available < width * 3 {
        return;
    }
    let mut x = end - width * 3;
    for (choice, label, icon, command) in [
        (markdown_ui::Mode::Text, "Text", icons::Icon::Text, "view.markdownText"),
        (markdown_ui::Mode::Preview, "Preview", icons::Icon::Markdown, "view.markdownPreview"),
        (markdown_ui::Mode::Split, "Split", icons::Icon::Split, "view.markdownSplit"),
    ] {
        tools.push(Tool {
            rect: Rect { x, y: area.y, w: width, h: area.height },
            icon,
            command,
            enabled: true,
            selected: choice == mode,
            label: labels.then_some(label),
        });
        x += width;
    }
}

impl MenuBar {
    pub fn refresh_labels(&mut self, preset: Preset, bindings: &[Binding], mode: Mode) {
        self.labels = self.keys.labels(preset, bindings, mode);
    }
    /// Returns true when an open menu must repaint with the new labels.
    /// Closed menus refresh lazily when they open.
    pub fn settings_changed(&mut self, preset: Preset, bindings: &[Binding], mode: Mode) -> bool {
        if !self.state.is_open() {
            return false;
        }
        let labels = self.keys.labels(preset, bindings, mode);
        let changed = labels != self.labels;
        self.labels = labels;
        changed
    }
}

/// An open menu owns keyboard input, so IME text never reaches the document
/// behind it; otherwise the usual capture decides.
pub(super) fn ime_target(menu_open: bool, capture: impl FnOnce() -> ime::Destination) -> ime::Destination {
    if menu_open { ime::Destination::Cancelled } else { capture() }
}

/// Geometry of one drawn list. It names its menu, so a pointer event that
/// arrives after the state changed but before the next paint is rejected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Dropdown {
    pub menu: usize,
    pub area: Rect,
    /// Entry index and its row rectangle, for visible items only.
    pub rows: Vec<(usize, Rect)>,
    pub separators: Vec<Rect>,
    /// First visible entry and the largest useful value.
    pub scroll: usize,
    pub max_scroll: usize,
    /// Scroll indicator strips, present while content is hidden that way.
    pub up: Option<TabArea>,
    pub down: Option<TabArea>,
}

impl Dropdown {
    /// The item under `pointer`, only if this geometry belongs to the open menu.
    pub fn row_at(&self, state: State, pointer: (usize, usize)) -> Option<(usize, &'static str)> {
        let State::Open { menu, .. } = state else { return None };
        if menu != self.menu {
            return None;
        }
        let (index, _) = self.rows.iter().find(|(_, rect)| rect.contains(pointer))?;
        match MENUS.get(menu)?.entries.get(*index)? {
            Item(_, command) => Some((*index, command)),
            Separator => None,
        }
    }
}

fn entry_height(entry: &Entry, m: &Metrics) -> usize {
    if *entry == Separator { m.separator } else { m.item }
}

/// Vertical room for entries when the list would not fit below the bar, or
/// None when every entry fits.
fn scroll_room(menu: usize, y: usize, window_h: usize, m: &Metrics) -> Option<usize> {
    let entries = MENUS[menu].entries;
    let full = 2 * m.xs + entries.iter().map(|e| entry_height(e, m)).sum::<usize>();
    let limit = window_h.saturating_sub(y);
    (full > limit).then(|| limit.saturating_sub(2 * m.xs + 2 * arrow_height(m)))
}

fn arrow_height(m: &Metrics) -> usize {
    m.dip(tok::LG)
}

/// Smallest first entry from which the rest of the list fits in `room`.
fn max_scroll(menu: usize, room: usize, m: &Metrics) -> usize {
    let entries = MENUS[menu].entries;
    let mut used = 0;
    for (index, entry) in entries.iter().enumerate().rev() {
        used += entry_height(entry, m);
        if used > room {
            return (index + 1).min(entries.len() - 1);
        }
    }
    0
}

/// Scroll position that keeps `item` fully visible, changing `scroll` as little
/// as possible.
pub(super) fn reveal(menu: usize, item: usize, scroll: usize, y: usize, window_h: usize, m: &Metrics) -> usize {
    let Some(room) = scroll_room(menu, y, window_h, m) else { return 0 };
    let entries = MENUS[menu].entries;
    let mut scroll = scroll.min(item);
    while scroll < item && entries[scroll..=item].iter().map(|e| entry_height(e, m)).sum::<usize>() > room {
        scroll += 1;
    }
    scroll.min(max_scroll(menu, room, m))
}

/// Row geometry for a list of `width` at `(x, y)`; no font needed.
pub(super) fn layout_rows(
    menu: usize,
    (x, y): (usize, usize),
    width: usize,
    window_h: usize,
    m: &Metrics,
    scroll: usize,
) -> Dropdown {
    let entries = MENUS[menu].entries;
    // Rows start `xs` inside the popup frame, concentric with its corner.
    let frame = m.xs;
    let full = 2 * frame + entries.iter().map(|e| entry_height(e, m)).sum::<usize>();
    let height = full.min(window_h.saturating_sub(y));
    let area = Rect { x, y, w: width, h: height };
    let room = scroll_room(menu, y, window_h, m);
    let (scroll, max_scroll, arrow) = match room {
        Some(room) => {
            let max = max_scroll(menu, room, m);
            (scroll.min(max), max, arrow_height(m))
        }
        None => (0, 0, 0),
    };
    let inner_w = width.saturating_sub(2 * frame);
    let mut dropdown = Dropdown { menu, area, scroll, max_scroll, ..Default::default() };
    if inner_w == 0 || height <= 2 * frame + 2 * arrow {
        return dropdown;
    }
    let bottom = y + height - frame - arrow;
    let mut top = y + frame + arrow;
    let mut last = scroll;
    for (index, entry) in entries.iter().enumerate().skip(scroll) {
        let h = entry_height(entry, m);
        if top + h > bottom {
            break;
        }
        let rect = Rect { x: x + frame, y: top, w: inner_w, h };
        if *entry == Separator {
            dropdown.separators.push(rect);
        } else {
            dropdown.rows.push((index, rect));
        }
        last = index;
        top += h;
    }
    if arrow > 0 {
        let strip = |y| TabArea { x: x + frame, y, width: inner_w, height: arrow };
        dropdown.up = (scroll > 0).then(|| strip(area.y + frame));
        dropdown.down = (last + 1 < entries.len()).then(|| strip(bottom));
    }
    dropdown
}

/// One area per menu. Titles that do not fit are empty instead of cut off, so
/// they never reach the window buttons beside the row; the keyboard still opens
/// their menus.
pub(super) fn title_areas(area: TabArea, m: &Metrics, font: Option<&mut font::UiFont>) -> Vec<TabArea> {
    let end = area.x + area.width;
    let pad = m.dip(tok::SM);
    let mut x = area.x + m.dip(tok::XS);
    let mut font = font;
    MENUS
        .iter()
        .map(|menu| {
            let label = text(menu.title);
            let width =
                font.as_deref_mut().map_or(label.len() * m.dip(tok::SM), |font| font.small().width(&label)) + 2 * pad;
            let fits = x + width <= end;
            let title = TabArea { x: x.min(end), y: area.y, width: if fits { width } else { 0 }, height: area.height };
            // After the first title without room, none follows.
            x = if fits { x + width } else { end };
            title
        })
        .collect()
}

pub(super) fn dropdown(
    menu: usize,
    title: TabArea,
    window: (usize, usize),
    m: &Metrics,
    font: &mut font::UiFont,
    labels: &HashMap<&'static str, String>,
    scroll: usize,
) -> Dropdown {
    let (mut label_w, mut key_w) = (0, 0);
    let sizes = desktop::Sizes::new(m);
    for entry in MENUS[menu].entries {
        if let Item(label, command) = entry {
            label_w = label_w.max(font.width(&text(label)));
            key_w =
                key_w.max(labels.get(command).map_or(0, |key| desktop::keycaps_width(font, key, &sizes, usize::MAX)));
        }
    }
    let keys = if key_w > 0 { m.xxl + key_w } else { 0 };
    let content = m.md + check_width(menu, m) + label_w + keys + m.md;
    let width = (content + 2 * m.xs).max(m.menu_min).min(window.0);
    let x = title.x.min(window.0.saturating_sub(width));
    layout_rows(menu, (x, title.y + title.height), width, window.1, m, scroll)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_bar(
    bar: &MenuBar,
    area: TabArea,
    pixels: &mut [u32],
    stride: usize,
    font: Option<&mut font::UiFont>,
    theme: &kwil_core_commands::theme::Theme,
    m: &Metrics,
    hover: Hover,
    (bg, fg): (u32, u32),
) {
    use kwil_core_commands::theme::UiRole;
    let border = theme_ui::rgb(theme, UiRole::Border);
    let rect = tabs::rect(area);
    Canvas::new(pixels, stride).fill(rect, bg);
    // Crisp 1px hairline separating the menu row from the text below.
    Canvas::new(pixels, stride).fill(
        Rect { x: rect.x, y: (rect.y + rect.h).saturating_sub(m.line), w: rect.w, h: m.line.min(rect.h) },
        chrome::mix(bg, border, 0x80),
    );
    let Some(font) = font else { return };
    let font = font.small();
    let baseline = font.baseline(area.y, area.height);
    let inset = m.dip(chrome::tok::XS).min(area.height / 4);
    for (index, (menu, title)) in MENUS.iter().zip(&bar.titles).enumerate().filter(|(_, (_, t))| t.width > 0) {
        let selected = bar.state.menu() == Some(index);
        if selected || hover == Hover::Title(index) {
            let open = matches!(bar.state, State::Open { menu: open, .. } if open == index);
            let color = if open { chrome::pressed_color(bg, fg) } else { chrome::hover_color(bg, fg) };
            Canvas::new(pixels, stride).round_rect(
                Rect { x: title.x, y: title.y + inset, w: title.width, h: title.height.saturating_sub(2 * inset) },
                m.radius,
                color,
            );
        }
        let label = text(menu.title);
        let x = title.x + title.width.saturating_sub(font.width(&label)) / 2;
        font.draw(pixels, stride, rect, x, baseline, &label, fg);
        if bar.cues {
            underline(pixels, stride, font, rect, x, baseline, menu.title, fg, m);
        }
    }
    let sep_inset = area.height / 4;
    let sep_color = chrome::mix(bg, border, 0x90);
    for pair in bar.toolbar.windows(2) {
        let (right_tool, left_tool) = (pair[0], pair[1]);
        if right_tool.label.is_some() || left_tool.label.is_some() {
            continue;
        }
        let left_end = left_tool.rect.x + left_tool.rect.w;
        if right_tool.rect.x > left_end + m.line {
            let sep_x = left_end + (right_tool.rect.x - left_end - m.line) / 2;
            Canvas::new(pixels, stride).fill(
                Rect { x: sep_x, y: area.y + sep_inset, w: m.line, h: area.height.saturating_sub(2 * sep_inset) },
                sep_color,
            );
        }
    }
    for tool in &bar.toolbar {
        let r = tool.rect;
        if tool.selected || (bar.toolbar_hover == Some(tool.command) && tool.enabled) {
            Canvas::new(pixels, stride).round_rect(
                Rect { x: r.x, y: r.y + inset, w: r.w, h: r.h.saturating_sub(2 * inset) },
                m.radius,
                if tool.selected {
                    chrome::selected_color(bg, theme_ui::rgb(theme, UiRole::Selection))
                } else {
                    chrome::hover_color(bg, fg)
                },
            );
        }
        icons::draw(
            pixels,
            stride,
            tool.icon,
            ((r.x + if tool.label.is_some() { m.dip(tok::MD) } else { r.w / 2 }) as f32, (r.y + r.h / 2) as f32),
            m.dip(tok::LG),
            if tool.enabled { fg } else { chrome::disabled_color(bg, fg) },
        );
        if let Some(label) = tool.label {
            font.draw(pixels, stride, r, r.x + m.dip(tok::XL), baseline, label, fg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn underline(
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    clip: Rect,
    x: usize,
    baseline: usize,
    label: &str,
    color: u32,
    m: &Metrics,
) {
    if let Some((_, index)) = mnemonic(label) {
        let (offset, width) = font.offset_of(&text(label), index);
        let y = baseline + m.dip(tok::XXS).min(font.descent.max(1));
        let line = Rect { x: x + offset, y, w: width, h: m.line };
        if line.y + line.h <= clip.y + clip.h {
            Canvas::new(pixels, stride).fill(line, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_dropdown(
    bar: &MenuBar,
    dropdown: &Dropdown,
    available: &Available,
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    theme: &kwil_core_commands::theme::Theme,
    m: &Metrics,
) {
    let State::Open { menu, item, keyboard } = bar.state else { return };
    let Some(entries) = MENUS.get(menu).filter(|_| dropdown.menu == menu).map(|menu| menu.entries) else {
        return;
    };
    let c = desktop::Colors::new(theme);
    let s = desktop::Sizes::new(m);
    let area = dropdown.area;
    desktop::popup(pixels, stride, area, &c, &s);
    let inner = desktop::inset(area, s.hairline);
    for separator in &dropdown.separators {
        let line = Rect {
            x: separator.x + m.md / 2,
            y: separator.y + separator.h / 2,
            w: separator.w.saturating_sub(m.md),
            h: m.line,
        };
        Canvas::new(pixels, stride).fill(line, chrome::mix(c.surface, c.border, 0xc0));
    }
    // Chevrons mark entries hidden above or below a list taller than the window.
    for (strip, up) in [(dropdown.up, true), (dropdown.down, false)] {
        if let Some(strip) = strip {
            let (cx, cy) = (strip.x as f32 + strip.width as f32 / 2.0, strip.y as f32 + strip.height as f32 / 2.0);
            icons::draw(
                pixels,
                stride,
                if up { icons::Icon::Up } else { icons::Icon::Down },
                (cx, cy),
                m.dip(tok::MD),
                c.muted,
            );
        }
    }
    for &(index, row) in &dropdown.rows {
        let Some(&Item(label, command)) = entries.get(index) else { continue };
        let usable = enabled(available, command);
        let highlighted = item == Some(index) && usable;
        desktop::row(pixels, stride, row, desktop::RowState::new(highlighted, false), &c, &s);
        let color = if usable { c.fg } else { c.disabled };
        let baseline = font.baseline(row.y, row.h);
        let name = text(label);
        let check = check_width(menu, m);
        if checked(available, command) == Some(true) {
            let center = ((row.x + m.md + check / 3) as f32, (row.y + row.h / 2) as f32);
            icons::draw(pixels, stride, icons::Icon::Check, center, m.dip(tok::LG), color);
        }
        let x = row.x + m.md + check;
        font.draw(pixels, stride, inner, x, baseline, &name, color);
        if keyboard || bar.cues {
            underline(pixels, stride, font, inner, x, baseline, label, color, m);
        }
        if let Some(keys) = bar.labels.get(command) {
            // Accelerators are keycaps, as in the palette; a disabled item's
            // caps lose their fill and dim their text.
            let caps = desktop::Colors { fg: color, control: if usable { c.control } else { c.surface }, ..c };
            let width = desktop::keycaps_width(font, keys, &s, row.w / 2);
            let at = Rect { x: (row.x + row.w).saturating_sub(m.md + width), y: row.y, w: width, h: row.h };
            desktop::keycaps(pixels, stride, font, at, at.x, keys, &caps, &s);
        }
    }
}

const WHEEL_ROWS: usize = 3;

impl App {
    pub(super) fn ime_preedit(&mut self, text: &str) {
        if self.menu.state.is_open() || self.language_owns_input() {
            // Reject composition without relinquishing the menu's keyboard and
            // mouse ownership. A later Commit remains cancelled after dismissal.
            self.ime_destination = Some(ime::Destination::Cancelled);
            self.composing = false;
        } else {
            if ime::starts_composition(self.composing, text) {
                // While a step is on its way the caret is not known yet.
                self.ime_destination = (!self.wrap_input_waits()).then(|| self.ime_capture());
            }
            // Empty preedit can precede Commit; retain its destination.
            self.composing = !text.is_empty();
        }
    }

    pub(super) fn menu_available(&self) -> Available {
        let editor = self.view.editor();
        let tabs = self.view.session().tabs();
        Available {
            editor: editor.is_some(),
            markdown: self.is_markdown_document(),
            log: self.is_log_document(),
            selection: editor.is_some_and(|editor| editor.cursors().iter().any(|cursor| cursor.anchor != cursor.head)),
            palette: self.palette.is_some(),
            settings: self.settings_panel.is_some(),
            recent: !self.view.session().recent().is_empty(),
            closed: !self.view.session().closed().is_empty(),
            folder: self.folder.list.root().is_some(),
            folder_list: self.folder_shown(),
            dirty: tabs.iter().any(|tab| {
                self.view
                    .view(tab.id)
                    .and_then(View::editor)
                    .map_or(tab.revision != tab.saved_revision, |editor| editor.document().is_dirty())
            }),
            search: self.search.is_some() && self.view.editor().is_some(),
            zoom_in: self.zoom.would_change("view.zoomIn"),
            zoom_out: self.zoom.would_change("view.zoomOut"),
            zoom_reset: self.zoom.would_change("view.zoomReset"),
            path: self.view.tab_path(self.view.active_id()).is_some(),
            compressed: editor.is_some_and(|editor| editor.document().compression.badge().is_some()),
            wrap: self.settings.editor.word_wrap,
            whitespace: self.settings.editor.show_whitespace,
            guides: self.settings.editor.indent_guides,
            hex: self.view.hex_active(),
            following: self.logs.is_following(),
            undo: editor.is_some_and(|editor| editor.document().buffer().can_undo()),
            redo: editor.is_some_and(|editor| editor.document().buffer().can_redo()),
            markdown_mode: Some(self.markdown_mode()),
        }
    }

    /// Menus never compete with a modal card, the save prompt or an IME.
    fn menu_allowed(&self) -> bool {
        !self.language_owns_input()
            && !self.settings_open()
            && !self.palette_open()
            && self.save_path.is_none()
            && !self.composing
    }

    pub(super) fn menu_set(&mut self, state: State, cues: bool) {
        if state == self.menu.state && cues == self.menu.cues {
            return;
        }
        if state.is_open() && !self.menu.state.is_open() {
            let mode = self.keys.as_ref().map_or(Mode::Insert, |keys| keys.mode());
            self.menu.refresh_labels(self.settings.keymap, &self.settings.bindings, mode);
            // The menu owns keyboard input now. A composition captured for the
            // document is cancelled, never redirected (same rule as the palette).
            if self.ime_destination.is_some() || self.composing {
                self.ime_destination = Some(ime::Destination::Cancelled);
                self.composing = false;
            }
        }
        if state.is_open() {
            self.close_context();
            self.cancel_logs_composition();
            self.logs_ime = None;
            self.drag = None;
            self.selecting = false;
            if let Some(keys) = &mut self.keys {
                keys.cancel_pending();
            }
        }
        if !matches!((state, self.menu.state), (State::Open { menu: a, .. }, State::Open { menu: b, .. }) if a == b) {
            self.menu.scroll = 0;
        }
        self.accessibility_dirty = true;
        self.menu.state = state;
        self.menu.cues = cues && state.is_open();
        self.menu_dirty = true;
        self.chrome_dirty = true;
        self.request_frame();
    }

    /// IME destination for a new composition or an uncaptured commit.
    pub(super) fn ime_capture(&self) -> ime::Destination {
        let nowhere = self.menu.state.is_open() || self.folder_has_keys();
        ime_target(nowhere, || self.capture_input_destination())
    }

    /// Accepted settings changed: an open list shows the new effective keymap
    /// at once (Alt ownership reads the same keymap on its next key).
    pub(super) fn menu_settings_changed(&mut self) {
        let mode = self.keys.as_ref().map_or(Mode::Insert, |keys| keys.mode());
        if self.menu.settings_changed(self.settings.keymap, &self.settings.bindings, mode) {
            self.menu_dirty = true;
            self.chrome_dirty = true;
            self.request_frame();
        }
    }

    pub(super) fn request_frame(&mut self) {
        if let Some(dialog) = &self.desktop_window {
            dialog.gfx.window.request_redraw();
            return;
        }
        if let Some(gfx) = &self.gfx {
            self.redraw_requested = true;
            gfx.window.request_redraw();
        }
    }

    /// Alt pressed and released alone toggles keyboard focus on the bar.
    pub(super) fn menu_alt(&mut self, event: &KeyEvent) -> bool {
        let alt = matches!(event.logical_key, Key::Named(NamedKey::Alt));
        if event.state == ElementState::Pressed {
            if alt && !event.repeat {
                self.menu.alt_tap = !self.mods.control_key() && !self.mods.shift_key() && !self.mods.super_key();
            } else if !alt {
                self.menu.alt_tap = false;
            }
            return false;
        }
        if !alt || !std::mem::take(&mut self.menu.alt_tap) {
            return false;
        }
        if self.wrap_input_waits() {
            self.wrap_wait(wrap_input::Input::MenuBar);
            return true;
        }
        self.menu_bar_toggle()
    }
    pub(super) fn menu_bar_toggle(&mut self) -> bool {
        if self.menu.state.is_open() {
            self.menu_set(State::Closed, false);
        } else if self.menu_allowed() {
            self.menu_set(State::Bar(0), true);
        } else {
            return false;
        }
        true
    }

    pub(super) fn menu_key(&mut self, el: Option<&ActiveEventLoop>, event: &HostKey<'_>) -> bool {
        let available = self.menu_available();
        let usable = |command: &str| enabled(&available, command);
        let open = self.menu.state.is_open();
        if !open && !self.menu_allowed() {
            return false;
        }
        // Alt+letter follows one rule whether or not a menu is open: the keymap
        // (binding or explicit unbind) first, then title mnemonics. It never
        // activates an item of the open list.
        let only_alt = self.mods.alt_key() && !self.mods.control_key() && !self.mods.super_key();
        if only_alt
            && let Key::Character(c) = &event.logical_key
            && let Some(c) = c.chars().next()
        {
            let owned = input::chord(&event.logical_key, self.mods).is_some_and(|chord| {
                let mode = self.keys.as_ref().map_or(Mode::Insert, |keys| keys.mode());
                self.menu.keys.owns(self.settings.keymap, &self.settings.bindings, mode, chord)
            });
            return match alt_letter(owned, c) {
                AltLetter::Keymap => {
                    self.menu_set(State::Closed, false);
                    false
                }
                AltLetter::Open(menu) => {
                    self.menu_set(State::open(menu, &usable), true);
                    self.menu.reveal = true;
                    true
                }
                AltLetter::Nothing => open,
            };
        }
        if !open {
            if matches!(event.logical_key, Key::Named(NamedKey::F10))
                && self.mods.is_empty()
                && let Some(chord) = input::chord(&event.logical_key, self.mods)
            {
                let mode = self.keys.as_ref().map_or(Mode::Insert, |keys| keys.mode());
                if !self.menu.keys.owns(self.settings.keymap, &self.settings.bindings, mode, chord) {
                    self.menu_set(State::Bar(0), true);
                    return true;
                }
            }
            return false;
        }
        if self.mods.control_key() || self.mods.super_key() {
            // A shortcut while the menu has focus runs as usual.
            self.menu_set(State::Closed, false);
            return false;
        }
        let key = match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => MenuKey::Left,
            Key::Named(NamedKey::ArrowRight) => MenuKey::Right,
            Key::Named(NamedKey::ArrowUp) => MenuKey::Up,
            Key::Named(NamedKey::ArrowDown) => MenuKey::Down,
            Key::Named(NamedKey::Home) => MenuKey::Home,
            Key::Named(NamedKey::End) => MenuKey::End,
            Key::Named(NamedKey::Enter | NamedKey::Space) => MenuKey::Enter,
            Key::Named(NamedKey::Escape) => MenuKey::Escape,
            Key::Named(NamedKey::Tab) if self.mods.shift_key() => MenuKey::Left,
            Key::Named(NamedKey::Tab) => MenuKey::Right,
            Key::Named(NamedKey::F10) => {
                // F10 leaves the menu from any depth.
                self.menu_set(State::Closed, false);
                return true;
            }
            Key::Character(c) => match c.chars().next() {
                Some(c) => MenuKey::Char(c),
                None => return true,
            },
            _ => return true,
        };
        let (next, command) = self.menu.state.key(key, &usable);
        self.menu_set(next, next.is_open());
        self.menu.reveal = true;
        if let Some(command) = command {
            self.run_menu_command(el, command);
        }
        true
    }

    /// Returns true when the click belonged to the menu (including a dismissing
    /// click outside an open menu, which is consumed like a native menu).
    pub(super) fn menu_mouse(&mut self, el: Option<&ActiveEventLoop>) -> bool {
        if !self.menu_allowed() {
            return false;
        }
        let pointer = self.pointer;
        let size = self.pending_resize.unwrap_or(self.size);
        if self.menu.toolbar_surface == Some((size.0, size.1, self.ui.scale.to_bits()))
            && let Some(tool) = self.menu.toolbar.iter().find(|t| t.rect.contains(pointer)).copied()
        {
            if tool.enabled && enabled(&self.menu_available(), tool.command) {
                self.menu_set(State::Closed, false);
                self.run_menu_command(el, tool.command);
            }
            return true;
        }
        if let Some(dropdown) = self.current_dropdown()
            && dropdown.area.contains(pointer)
        {
            if dropdown.up.is_some_and(|strip| strip.contains(pointer.0, pointer.1)) {
                self.menu_scroll_by(&dropdown, true, WHEEL_ROWS);
                return true;
            }
            if dropdown.down.is_some_and(|strip| strip.contains(pointer.0, pointer.1)) {
                self.menu_scroll_by(&dropdown, false, WHEEL_ROWS);
                return true;
            }
            if let Some((_, command)) = dropdown.row_at(self.menu.state, pointer)
                && enabled(&self.menu_available(), command)
            {
                self.menu_set(State::Closed, false);
                self.run_menu_command(el, command);
            }
            return true;
        }
        if let Some(index) = self.menu.titles.iter().position(|title| title.contains(pointer.0, pointer.1)) {
            let next = match self.menu.state {
                State::Open { menu, .. } if menu == index => State::Closed,
                _ => State::Open { menu: index, item: None, keyboard: false },
            };
            self.menu_set(next, false);
            return true;
        }
        if self.menu.state.is_open() {
            self.menu_set(State::Closed, false);
            return true;
        }
        false
    }

    /// Pointer tracking while a list is open: hovering another title switches
    /// menus and hovering a row highlights it.
    pub(super) fn menu_track(&mut self) {
        let State::Open { menu, item, keyboard } = self.menu.state else { return };
        let pointer = self.pointer;
        if let Some(index) = self.menu.titles.iter().position(|title| title.contains(pointer.0, pointer.1)) {
            if index != menu {
                self.menu_set(State::Open { menu: index, item: None, keyboard: false }, self.menu.cues);
            }
            return;
        }
        let available = self.menu_available();
        let dropdown = self.current_dropdown();
        let inside = dropdown.as_ref().is_some_and(|d| d.area.contains(pointer));
        let row = dropdown
            .as_ref()
            .and_then(|dropdown| dropdown.row_at(self.menu.state, pointer))
            .filter(|(_, command)| enabled(&available, command))
            .map(|(index, _)| index);
        if (inside || (!keyboard && item.is_some())) && row != item {
            self.menu_set(State::Open { menu, item: row, keyboard }, self.menu.cues);
        }
    }

    fn menu_scroll_by(&mut self, dropdown: &Dropdown, up: bool, rows: usize) {
        let scroll = if up {
            dropdown.scroll.saturating_sub(rows)
        } else {
            dropdown.scroll.saturating_add(rows).min(dropdown.max_scroll)
        };
        if scroll != self.menu.scroll {
            self.menu.scroll = scroll;
            self.menu.reveal = false;
            self.menu_dirty = true;
            self.request_frame();
        }
    }

    /// The drawn list, only while it still belongs to the open menu.
    fn current_dropdown(&self) -> Option<Dropdown> {
        let State::Open { menu, .. } = self.menu.state else { return None };
        self.menu.dropdown.clone().filter(|dropdown| dropdown.menu == menu)
    }

    /// Wheel over an open list scrolls it; any wheel is consumed while a menu
    /// has focus so the document never scrolls underneath.
    pub(super) fn menu_wheel(&mut self, steps: i64) -> bool {
        if !self.menu.state.is_open() {
            return false;
        }
        if steps != 0
            && let Some(dropdown) = self.current_dropdown()
            && dropdown.area.contains(self.pointer)
        {
            self.menu_scroll_by(&dropdown, steps < 0, steps.unsigned_abs() as usize);
        }
        true
    }

    pub(super) fn toolbar_track(&mut self) {
        let hovered = self
            .menu
            .toolbar
            .iter()
            .find(|tool| tool.enabled && tool.rect.contains(self.pointer))
            .map(|tool| tool.command);
        if hovered != self.menu.toolbar_hover {
            self.menu.toolbar_hover = hovered;
            self.chrome_dirty = true;
            self.request_frame();
        }
    }

    /// Runs a menu command through the same path as the palette and bindings.
    pub(super) fn run_menu_command(&mut self, el: Option<&ActiveEventLoop>, command: &'static str) {
        if self.wrap_input_waits() {
            return self.wrap_wait(wrap_input::Input::Command(command));
        }
        if command == ABOUT {
            self.about.start(&self.proxy);
            if let Some(el) = el {
                self.sync_desktop_window(el);
            }
            self.request_frame();
            return;
        }
        if command == "file.quit" {
            return self.request_close(el, false);
        }
        if self.search_menu_edit(command) {
            return;
        }
        // The palette's command path owns settings/palette dispatch and the Vim
        // model split; zoom and file commands reach their hosts through `edit`.
        self.palette_action(kwil_core_commands::palette::PaletteAction::Command(command));
        if self.may_exit()
            && let Some(el) = el
        {
            el.exit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropdown_rows_use_the_menu_item_token_on_every_platform() {
        for scale in [1.0, 1.25, 2.0] {
            let m = Metrics::new(scale);
            let item = MENUS.iter().flat_map(|menu| menu.entries).find(|e| matches!(e, Item(..))).unwrap();
            assert_eq!(entry_height(item, &m), desktop::Sizes::new(&m).menu_item, "dropdown row at {scale}");
        }
    }

    fn all(_: &str) -> bool {
        true
    }

    #[test]
    fn every_item_is_a_registered_command_with_unique_mnemonics() {
        let mut titles = std::collections::HashSet::new();
        for menu in MENUS {
            assert!(titles.insert(mnemonic(menu.title).unwrap().0), "duplicate title mnemonic in {}", menu.title);
            let mut keys = std::collections::HashSet::new();
            assert!(
                !matches!(menu.entries.first(), Some(Separator)) && !matches!(menu.entries.last(), Some(Separator))
            );
            for entry in menu.entries {
                if let Item(label, command) = entry {
                    assert!(
                        *command == ABOUT || kwil_core_commands::command(command).is_some(),
                        "{label} runs unknown command {command}"
                    );
                    let (key, _) = mnemonic(label).unwrap_or_else(|| panic!("{label} has no mnemonic"));
                    assert!(keys.insert(key), "duplicate mnemonic {key} in {}", menu.title);
                }
            }
        }
        let names: Vec<_> = MENUS.iter().map(|menu| text(menu.title)).collect();
        assert_eq!(names, ["File", "Edit", "Search", "View", "Format", "Tools", "Help"]);
    }

    #[test]
    fn keyboard_navigation_skips_separators_and_disabled_items_and_activates_with_enter() {
        // Edit: Undo, Redo, |, Cut, Copy, Paste ... with no selection.
        let available =
            Available { editor: true, palette: true, settings: true, undo: true, redo: true, ..Default::default() };
        let usable = |command: &str| enabled(&available, command);
        let edit = title_for('e').unwrap();
        let open = State::open(edit, &usable);
        assert_eq!(open, State::Open { menu: edit, item: Some(0), keyboard: true });
        let (redo, _) = open.key(MenuKey::Down, &usable);
        let (paste, _) = redo.key(MenuKey::Down, &usable);
        assert_eq!(paste, State::Open { menu: edit, item: Some(5), keyboard: true }, "Cut and Copy need a selection");
        let (back, _) = paste.key(MenuKey::Up, &usable);
        assert_eq!(back, redo);
        let (wrapped, _) = open.key(MenuKey::Up, &usable);
        let last = MENUS[edit].entries.len() - 1;
        assert_eq!(wrapped, State::Open { menu: edit, item: Some(last), keyboard: true });
        assert_eq!(paste.key(MenuKey::Enter, &usable), (State::Closed, Some("edit.paste")));
        // A disabled item cannot be activated by its mnemonic or by Enter.
        assert_eq!(paste.key(MenuKey::Char('t'), &usable), (paste, None));
        let on_cut = State::Open { menu: edit, item: Some(3), keyboard: true };
        assert_eq!(on_cut.key(MenuKey::Enter, &usable), (on_cut, None));
        let with_selection = Available { selection: true, ..available };
        assert_eq!(
            on_cut.key(MenuKey::Enter, &|command: &str| enabled(&with_selection, command)),
            (State::Closed, Some("edit.cut"))
        );
    }

    #[test]
    fn bar_focus_arrows_mnemonics_and_escape_follow_windows_conventions() {
        let usable = all;
        let (right, _) = State::Bar(0).key(MenuKey::Right, &usable);
        assert_eq!(right, State::Bar(1));
        let (left, _) = State::Bar(0).key(MenuKey::Left, &usable);
        assert_eq!(left, State::Bar(MENUS.len() - 1), "arrows wrap around the bar");
        let (opened, _) = State::Bar(3).key(MenuKey::Down, &usable);
        assert_eq!(opened, State::Open { menu: 3, item: Some(0), keyboard: true });
        // Left/right in an open list moves to the neighbouring open menu.
        let (neighbour, _) = opened.key(MenuKey::Right, &usable);
        assert_eq!(neighbour.menu(), Some(4));
        assert!(matches!(neighbour, State::Open { item: Some(_), .. }));
        // Escape steps back to the bar, then closes.
        let (bar, _) = opened.key(MenuKey::Escape, &usable);
        assert_eq!(bar, State::Bar(3));
        assert_eq!(bar.key(MenuKey::Escape, &usable), (State::Closed, None));
        // A mouse-opened list closes fully on Escape.
        let mouse = State::Open { menu: 0, item: None, keyboard: false };
        assert_eq!(mouse.key(MenuKey::Escape, &usable), (State::Closed, None));
        // Mnemonics: a title from the bar, then an item in the list.
        let (file, _) = State::Bar(4).key(MenuKey::Char('F'), &usable);
        assert_eq!(file.menu(), Some(0));
        assert_eq!(file.key(MenuKey::Char('s'), &usable), (State::Closed, Some("file.save")));
        assert_eq!(file.key(MenuKey::Char('x'), &usable), (State::Closed, Some("file.quit")));
        assert_eq!(State::Closed.key(MenuKey::Enter, &usable), (State::Closed, None));
    }

    #[test]
    fn stale_list_geometry_never_indexes_another_menu() {
        // File is drawn, then Left reaches Help before the next paint.
        let m = Metrics::new(1.0);
        let file = layout_rows(0, (0, 30), 300, 2000, &m, 0);
        let save_index = MENUS[0].entries.iter().position(|entry| matches!(entry, Item(_, "file.save"))).unwrap();
        let (_, save) = *file.rows.iter().find(|(index, _)| *index == save_index).unwrap();
        let pointer = (save.x + 2, save.y + 2);
        let open = |menu| State::Open { menu, item: None, keyboard: false };
        assert_eq!(file.row_at(open(0), pointer), Some((save_index, "file.save")));
        let help = title_for('h').unwrap();
        assert_eq!(file.row_at(open(help), pointer), None, "rows of File must not index Help");
        assert_eq!(file.row_at(State::Bar(0), pointer), None);
        // Even geometry mislabelled as Help is bounds-checked instead of panicking.
        let forged = Dropdown { menu: help, ..file.clone() };
        assert_eq!(forged.row_at(open(help), pointer), None);
    }

    #[test]
    fn alt_letters_switch_menus_or_yield_to_the_keymap_and_never_run_items() {
        let edit = title_for('e').unwrap();
        assert_eq!(alt_letter(false, 'e'), AltLetter::Open(edit));
        assert_eq!(alt_letter(false, 'E'), AltLetter::Open(edit));
        assert_eq!(alt_letter(true, 'e'), AltLetter::Keymap, "a bound or unbound chord stays the keymap's");
        assert_eq!(alt_letter(false, 'q'), AltLetter::Nothing);
        // A plain 'e' in the open File list is the Close All mnemonic, which is
        // why Alt+letter is decided before item mnemonics.
        assert_eq!(State::open(0, &all).key(MenuKey::Char('e'), &all), (State::Closed, Some("file.closeAll")));
        let mut keys = Keys::default();
        let mut owns = |s: &str| keys.owns(Preset::VsCode, &[], Mode::Insert, s.parse().unwrap());
        assert_eq!(alt_letter(owns("alt+e"), 'e'), AltLetter::Open(edit));
        assert_eq!(alt_letter(owns("alt+z"), 'z'), AltLetter::Keymap, "VS Code Alt+Z stays Word Wrap");
    }

    #[test]
    fn a_list_taller_than_the_window_scrolls_to_every_item() {
        let m = Metrics::new(1.0);
        let (height, top) = (300, m.menu);
        let entries = MENUS[0].entries;
        let last = entries.len() - 1;
        let first = layout_rows(0, (0, top), 300, height, &m, 0);
        assert!(first.max_scroll > 0 && first.down.is_some() && first.up.is_none());
        assert!(!first.rows.iter().any(|(index, _)| *index == last), "Exit starts below the window");
        let mut scroll = 0;
        for index in (0..entries.len()).filter(|index| entries[*index] != Separator) {
            scroll = reveal(0, index, scroll, top, height, &m);
            let list = layout_rows(0, (0, top), 300, height, &m, scroll);
            let (_, row) = list.rows.iter().find(|(i, _)| *i == index).expect("keyboard selection is visible");
            assert!(row.y >= top && row.y + row.h <= height, "selected row lies inside the window");
        }
        // Wheel steps clamp at the end, where Exit is reachable.
        let end = layout_rows(0, (0, top), 300, height, &m, usize::MAX);
        assert_eq!(end.scroll, end.max_scroll);
        assert!(end.rows.iter().any(|(index, _)| *index == last) && end.down.is_none() && end.up.is_some());
        let roomy = layout_rows(0, (0, top), 300, 2000, &m, 5);
        assert_eq!((roomy.scroll, roomy.max_scroll, roomy.up, roomy.down), (0, 0, None, None));
    }

    #[test]
    fn tiny_windows_never_underflow_list_geometry() {
        let m = Metrics::new(1.0);
        for (width, height) in [(0, 0), (3, 3), (7, 300), (8, 300), (9, 300), (300, 31), (300, 45)] {
            for (menu, spec) in MENUS.iter().enumerate() {
                let y = m.menu.min(height);
                let list = layout_rows(menu, (0, y), width, height, &m, 3);
                for (_, row) in &list.rows {
                    assert!(row.x + row.w <= width && row.y + row.h <= height, "{width}x{height} {row:?}");
                }
                let _ = list.row_at(State::Open { menu, item: None, keyboard: false }, (1, y + 6));
                let _ = reveal(menu, spec.entries.len() - 1, 0, y, height, &m);
            }
        }
    }

    #[test]
    fn ime_text_behind_an_open_menu_never_reaches_the_document() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        let length = |workspace: &Workspace| workspace.editor().unwrap().document().snapshot().len();
        // Open menu: no document capture is created and the commit is refused.
        let mut captured = false;
        let destination = ime_target(true, || {
            captured = true;
            ime::capture(&workspace, true)
        });
        assert!(!captured && matches!(destination, ime::Destination::Cancelled));
        ime::commit(&mut workspace, destination, "æ—¥æœ¬".into(), std::time::Duration::ZERO);
        assert_eq!(length(&workspace), 0, "IME text never lands behind the menu");
        // Closed menu: the same shared routing captures the editor as before.
        let destination = ime_target(false, || ime::capture(&workspace, true));
        ime::commit(&mut workspace, destination, "æ—¥æœ¬".into(), std::time::Duration::ZERO);
        assert_eq!(length(&workspace), "æ—¥æœ¬".len() as u64);
    }

    #[test]
    fn an_open_menu_relabels_on_settings_reload_and_a_closed_one_waits() {
        let tombstone = |keys: &str| Binding { keys: keys.into(), command: String::new(), context: None, mode: None };
        let bind = |keys: &str, command: &str| Binding {
            keys: keys.into(),
            command: command.into(),
            context: None,
            mode: None,
        };
        let mut bar = MenuBar { state: State::open(0, &all), ..Default::default() };
        bar.refresh_labels(Preset::VsCode, &[], Mode::Insert);
        assert_eq!(bar.labels.get("file.save").map(String::as_str), Some("Ctrl+S"));
        let reloaded = [tombstone("ctrl+s"), bind("ctrl+alt+w", "file.save"), bind("alt+f", "file.new")];
        assert!(bar.settings_changed(Preset::VsCode, &reloaded, Mode::Insert), "the open list repaints");
        assert_eq!(bar.labels.get("file.save").map(String::as_str), Some("Ctrl+Alt+W"));
        let chord = "alt+f".parse::<KeyChord>().unwrap();
        assert!(bar.keys.owns(Preset::VsCode, &reloaded, Mode::Insert, chord), "Alt+F now belongs to the keymap");
        let mut closed = MenuBar::default();
        assert!(!closed.settings_changed(Preset::VsCode, &reloaded, Mode::Insert));
        assert!(closed.labels.is_empty(), "closed menus relabel when they open");
    }

    #[test]
    fn search_items_wait_for_the_search_worker() {
        let available = Available { editor: true, palette: true, ..Default::default() };
        for entry in MENUS.iter().flat_map(|menu| menu.entries) {
            if let Item(label, command) = entry
                && command.starts_with("search.")
            {
                assert!(!enabled(&available, command), "{label}");
                assert!(enabled(&Available { search: true, ..available }, command), "{label}");
            }
        }
    }

    /// The menu bar is where people look first; a feature that is missing here
    /// does not exist for them.
    #[test]
    fn everyday_features_are_in_the_menu_bar_once() {
        let listed: Vec<&str> = MENUS
            .iter()
            .filter(|menu| menu.title != "&Help")
            .flat_map(|menu| menu.entries)
            .filter_map(|entry| match entry {
                Item(_, command) => Some(*command),
                Separator => None,
            })
            .collect();
        for command in [
            "file.openFolder",
            "file.closeFolder",
            "view.toggleFolderList",
            "file.reload",
            "search.findNext",
            "search.findPrevious",
            "search.findInFiles",
            "search.replaceInFiles",
            "view.toggleWordWrap",
            "view.toggleWhitespace",
            "theme.select",
            "edit.formatDocument",
            "file.setType",
            "file.setEncoding",
            "file.setLineEnding",
            "edit.sortLinesAscending",
            "edit.upperCase",
            "edit.selectAllMatches",
            "compare.files",
            "compare.saved",
            "log.toggleFollow",
            "log.filter",
        ] {
            assert_eq!(listed.iter().filter(|id| **id == command).count(), 1, "{command}");
        }
    }

    #[test]
    fn toggles_show_their_state_and_actions_never_do() {
        let on = Available { wrap: true, markdown: true, ..Default::default() };
        assert_eq!(checked(&on, "view.toggleWordWrap"), Some(true));
        assert_eq!(checked(&on, "view.toggleWhitespace"), Some(false));
        assert_eq!(checked(&on, "file.save"), None);
        let split = Available { markdown_mode: Some(markdown_ui::Mode::Split), ..on };
        assert_eq!(checked(&split, "view.markdownSplit"), Some(true));
        assert_eq!(checked(&split, "view.markdownText"), Some(false));
        let other = Available { markdown: false, ..split };
        assert_eq!(checked(&other, "view.markdownSplit"), Some(false), "no mode is on outside Markdown files");
        let m = Metrics::new(1.0);
        assert!(check_width(title_for('v').unwrap(), &m) > 0);
        assert_eq!(check_width(title_for('f').unwrap(), &m), 0, "menus without toggles stay flush left");
    }

    #[test]
    fn undo_and_redo_follow_the_document_history() {
        let (mut app, _events) = crate::search_ui::host_dispatch_tests::host("");
        let state = |app: &App| {
            let available = app.menu_available();
            (enabled(&available, "edit.undo"), enabled(&available, "edit.redo"))
        };
        assert_eq!(state(&app), (false, false), "an untouched document has nothing to undo");
        app.edit(input::Action::Text("text".into()));
        assert_eq!(state(&app), (true, false));
        app.edit(input::Action::Command("edit.undo"));
        assert_eq!(state(&app), (false, true));
        app.edit(input::Action::Command("edit.redo"));
        assert_eq!(state(&app), (true, false));
    }

    #[test]
    fn items_that_need_a_file_or_a_selection_wait_for_one() {
        let editor = Available { editor: true, ..Default::default() };
        assert!(!enabled(&editor, "compare.saved") && !enabled(&editor, "file.reload"));
        assert!(!enabled(&editor, "edit.formatSelection") && enabled(&editor, "edit.formatDocument"));
        assert!(!enabled(&editor, "file.saveUncompressedAs"));
        let saved = Available { path: true, selection: true, compressed: true, ..editor };
        for command in ["compare.saved", "file.reload", "edit.formatSelection", "file.saveUncompressedAs"] {
            assert!(enabled(&saved, command), "{command}");
        }
    }

    #[test]
    fn availability_reflects_real_gui_capabilities() {
        let none = Available::default();
        assert!(!enabled(&none, "edit.undo"), "editing commands need an editor");
        let clean = Available { editor: true, ..none };
        assert!(!enabled(&clean, "edit.undo") && !enabled(&clean, "edit.redo"), "nothing to undo yet");
        assert!(enabled(&Available { undo: true, ..clean }, "edit.undo"));
        assert!(!enabled(&none, "view.commandPalette"), "palette commands wait for the palette worker");
        assert!(!enabled(&none, "search.find"), "find is disabled until the GUI hosts the search card");
        assert!(enabled(&none, "navigation.goToLine"), "line mode does not need catalogue readiness");
        assert!(enabled(&Available { search: true, ..Default::default() }, "search.find"));
        assert!(enabled(&none, "file.new") && enabled(&none, "file.quit") && enabled(&none, ABOUT));
        let zoomed = Available { zoom_out: true, zoom_reset: true, ..none };
        assert!(!enabled(&zoomed, "view.zoomIn") && enabled(&zoomed, "view.zoomReset"));
    }

    #[test]
    fn palette_labels_include_bound_commands_absent_from_menus() {
        let binding = Binding { keys: "f6".into(), command: "settings.keymapVim".into(), context: None, mode: None };
        let labels = Keys::default().labels(Preset::VsCode, &[binding], Mode::Insert);
        assert_eq!(labels.get("settings.keymapVim").map(String::as_str), Some("F6"));
    }

    #[test]
    fn shortcut_labels_follow_overrides_and_tombstones() {
        let mut keys = Keys::default();
        let labels = keys.labels(Preset::VsCode, &[], Mode::Insert);
        assert_eq!(labels.get("file.save").map(String::as_str), Some("Ctrl+S"));
        assert_eq!(labels.get("view.zoomIn").map(String::as_str), Some("Ctrl+="));
        assert_eq!(pretty("ctrl+plus"), "Ctrl++");
        assert_eq!(pretty("ctrl+shift+p"), "Ctrl+Shift+P");
        let moved = [
            Binding { keys: "ctrl+s".into(), command: String::new(), context: None, mode: None },
            Binding { keys: "ctrl+alt+w".into(), command: "file.save".into(), context: None, mode: None },
        ];
        let labels = keys.labels(Preset::VsCode, &moved, Mode::Insert);
        assert_eq!(labels.get("file.save").map(String::as_str), Some("Ctrl+Alt+W"));
        // Alt mnemonics yield to bound chords and to explicit unbinds.
        let chord = |s: &str| s.parse::<KeyChord>().unwrap();
        assert!(!keys.owns(Preset::VsCode, &[], Mode::Insert, chord("alt+f")));
        assert!(keys.owns(Preset::VsCode, &[], Mode::Insert, chord("alt+z")), "VS Code binds Alt+Z");
        let unbound = [Binding { keys: "alt+f".into(), command: String::new(), context: None, mode: None }];
        assert!(keys.owns(Preset::VsCode, &unbound, Mode::Insert, chord("alt+f")));
    }
    #[test]
    #[cfg(windows)]
    fn all_menus_fit_a_small_window_and_never_reach_the_window_buttons() {
        use kwil_core_commands::settings::TabLayout;
        const SMALL: f64 = 640.0;
        for scale in [1.0, 1.5, 2.0] {
            let m = Metrics::new(scale);
            let caption = chrome::Caption { client: true, lead: m.dip(38.0), button: m.dip(44.0) };
            let m = Metrics { caption, ..m };
            let mut font = font::UiFont::load(m.text_px()).expect("Windows chrome face");
            for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
                for width in [m.dip(SMALL), m.dip(420.0), m.dip(200.0), 30] {
                    let lay = chrome::layout((width, m.dip(500.0)), &m, kind);
                    let titles = title_areas(lay.menu, &m, Some(&mut font));
                    let tools = toolbar(lay.menu, &titles, &m, &Available::default());
                    assert_eq!(titles.len(), MENUS.len(), "every menu keeps its index");
                    let shown = titles.iter().filter(|title| title.width > 0).count();
                    assert!(titles[..shown].iter().all(|title| title.width > 0), "only the last ones give way");
                    let end = lay.menu.x + lay.menu.width;
                    assert!(titles.iter().all(|title| title.x + title.width <= end), "{kind:?} {width} at {scale}");
                    assert!(tools.iter().all(|tool| tool.rect.x + tool.rect.w <= end), "{kind:?} {width} at {scale}");
                    if width == m.dip(SMALL) {
                        assert_eq!(shown, MENUS.len(), "{kind:?} shows all menus at {SMALL} DIP");
                        if kind == TabLayout::Horizontal {
                            assert_eq!(tools.len(), 7, "and the whole toolbar beside them");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn svg_command_buttons_fit_without_overlapping_menu_titles_and_keep_disabled_actions() {
        for scale in [1.0, 1.5, 2.0] {
            let m = Metrics::new(scale);
            let titles = [TabArea { x: 0, y: 0, width: m.dip(360.0), height: m.menu }];
            for width in [7, 320, 800, 1600] {
                let area = TabArea { x: 0, y: 0, width, height: m.menu };
                let tools = toolbar(area, &titles, &m, &Available::default());
                for tool in &tools {
                    assert!(tool.rect.x >= titles[0].width + m.xxl);
                    assert!(tool.rect.x + tool.rect.w <= width);
                }
                for pair in tools.windows(2) {
                    assert!(pair[1].rect.x + pair[1].rect.w <= pair[0].rect.x);
                }
                if let Some(search) = tools.iter().find(|t| t.command == "search.find") {
                    assert!(!search.enabled);
                }
            }
        }
    }
}
