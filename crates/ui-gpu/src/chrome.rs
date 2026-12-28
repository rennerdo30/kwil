//! Window chrome: DPI-scaled metrics, layout, the status model and small
//! anti-aliased primitives. Every size here comes from the monitor scale only;
//! editor zoom changes the text grid inside the body and nothing in the chrome.
use super::*;
use crate::canvas::Canvas;
use kwil_core_commands::settings::TabLayout;
use kwil_view_model::{SessionDocumentId, TabAction, TabArea, TabGeometry, TabSlot};

/// The one UI token table, in DIPs. `Metrics` and `desktop::Sizes` both read
/// these values, so no number has two names; they are scaled by the monitor
/// DPI only and never follow editor zoom.
pub(super) mod tok {
    /// Spacing scale.
    pub const XXS: f64 = 2.0;
    pub const XS: f64 = 4.0;
    pub const SM: f64 = 8.0;
    pub const MD: f64 = 12.0;
    pub const LG: f64 = 16.0;
    pub const XL: f64 = 24.0;
    pub const XXL: f64 = 32.0;
    /// Type scale, one rule for every screen: `DISPLAY` names the app (about,
    /// welcome); `TITLE` heads a card or page; `BODY` is menu, tab, status,
    /// row and control text; `SMALL` is secondary: hints, counts, key hints.
    /// Hierarchy is size and colour only (one regular weight).
    pub const SMALL: f64 = 13.0;
    pub const BODY: f64 = 15.0;
    pub const TITLE: f64 = 18.0;
    pub const DISPLAY: f64 = 30.0;
    /// Heights.
    pub const TEXT: f64 = 20.0;
    pub const CONTROL: f64 = 32.0;
    pub const MENU_ITEM: f64 = 32.0;
    pub const LIST_ROW: f64 = 36.0;
    pub const LIST_ROW_TALL: f64 = 44.0;
    pub const MENU_BAR: f64 = 30.0;
    /// The title row: tabs, or the menus while tabs are vertical.
    pub const TAB_STRIP: f64 = 36.0;
    pub const STATUS: f64 = 26.0;
    /// Free strip that always stays in the title row to drag the window by.
    pub const GRIP: f64 = 40.0;
    /// Width of the + button after the last tab.
    pub const NEW_TAB: f64 = 36.0;
    /// Space before the first tab: the Kwil logo, or the macOS window buttons.
    #[cfg(windows)]
    pub const LOGO_LEAD: f64 = 38.0;
    #[cfg(target_os = "macos")]
    pub const TRAFFIC_LIGHTS: f64 = 78.0;
    /// Radii: controls, rows and chips; cards, menus and popups.
    pub const RADIUS_SM: f64 = 4.0;
    pub const RADIUS_MD: f64 = 8.0;
    /// Accent indicator on a selected row or tab, and the scrollbar thumb inset.
    pub const INDICATOR: f64 = 3.0;
}

/// Logical size of menu, tab and status text.
pub(super) const UI_TEXT_DIP: f64 = tok::BODY;

/// Interaction state ramp: how far a state colour moves from the surface it
/// sits on toward the foreground (or, for `SELECTED`, toward the selection
/// role). Every painter derives hover, pressed, selected, disabled and faint
/// colours from these amounts, on card surfaces and on theme-coloured chrome
/// alike, so light and dark themes get the same hierarchy.
pub(super) mod ramp {
    pub const HOVER: u8 = 0x18;
    pub const PRESSED: u8 = 0x30;
    pub const SELECTED: u8 = 0xa0;
    pub const DISABLED: u8 = 0x66;
    pub const FAINT: u8 = 0x7a;
}

/// WCAG relative contrast of two colours.
#[cfg(test)]
pub(super) fn contrast(a: u32, b: u32) -> f64 {
    let luminance = |rgb: u32| {
        let part = |shift: u32| {
            let c = f64::from((rgb >> shift) & 0xff) / 255.0;
            if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub(super) fn hover_color(bg: u32, fg: u32) -> u32 {
    mix(bg, fg, ramp::HOVER)
}

pub(super) fn pressed_color(bg: u32, fg: u32) -> u32 {
    mix(bg, fg, ramp::PRESSED)
}

pub(super) fn selected_color(bg: u32, selection: u32) -> u32 {
    mix(bg, selection, ramp::SELECTED)
}

pub(super) fn disabled_color(bg: u32, fg: u32) -> u32 {
    mix(bg, fg, ramp::DISABLED)
}

/// What the window system leaves to the title row, in physical pixels. The
/// default is a window whose system draws its own title bar (Linux, dialogs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Caption {
    /// The title row is the window's title bar, so free space drags the window.
    pub client: bool,
    /// Space before the first control: the logo, or the macOS window buttons.
    pub lead: usize,
    /// Width of one window button; 0 where the system draws them.
    pub button: usize,
}

/// Physical pixel sizes for one monitor scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Metrics {
    pub scale: f64,
    pub caption: Caption,
    pub menu: usize,
    pub tabs: usize,
    pub status: usize,
    /// Scrollbar track thickness; the whole track is the hit area.
    pub bar: usize,
    pub min_thumb: usize,
    /// Gap between track edge and thumb.
    pub inset: usize,
    /// Spacing-scale steps shared with `desktop::Sizes` (`xs`, `md`, `xxl`).
    pub xs: usize,
    pub md: usize,
    pub close: usize,
    pub glyph: usize,
    pub indicator: usize,
    pub tab_min: usize,
    pub tab_max: usize,
    pub nav: usize,
    pub plus: usize,
    pub grip: usize,
    pub side: usize,
    pub row: usize,
    pub item: usize,
    pub separator: usize,
    pub menu_min: usize,
    pub xxl: usize,
    pub radius: usize,
    pub line: usize,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl Metrics {
    pub fn new(scale: f64) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 8.0) } else { 1.0 };
        let d = |dip: f64| ((dip * scale).round() as usize).max(1);
        Self {
            scale,
            caption: Caption::default(),
            menu: d(tok::MENU_BAR),
            tabs: d(tok::TAB_STRIP),
            status: d(tok::STATUS),
            bar: d(16.0),
            min_thumb: d(32.0),
            inset: d(tok::INDICATOR),
            xs: d(tok::XS),
            md: d(tok::MD),
            close: d(20.0),
            glyph: d(8.0),
            indicator: d(tok::INDICATOR),
            tab_min: d(96.0),
            tab_max: d(240.0),
            nav: d(28.0),
            plus: d(tok::NEW_TAB),
            grip: d(tok::GRIP),
            side: d(220.0),
            row: d(tok::CONTROL),
            item: d(tok::MENU_ITEM),
            separator: d(9.0),
            menu_min: d(240.0),
            xxl: d(tok::XXL),
            radius: d(tok::RADIUS_SM),
            line: d(1.0),
        }
    }
    pub fn text_px(&self) -> f32 {
        (UI_TEXT_DIP * self.scale) as f32
    }
    pub fn dip(&self, dip: f64) -> usize {
        ((dip * self.scale).round() as usize).max(1)
    }
}

/// Window regions in physical pixels. The body holds gutter, text and bars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Layout {
    /// The first row across the whole window; it holds the tabs, or the menus
    /// while tabs are vertical, and the window buttons.
    pub title: TabArea,
    /// Minimise, maximise and close; empty where the system draws them.
    pub buttons: [TabArea; 3],
    pub menu: TabArea,
    pub strip: TabArea,
    pub body: TabArea,
    pub status: TabArea,
}

pub(super) fn layout(size: (usize, usize), m: &Metrics, tabs: TabLayout) -> Layout {
    let (w, h) = size;
    let caption = m.caption;
    // A system title bar needs no taller row for the menus alone.
    let title_h = if tabs == TabLayout::Vertical && !caption.client { m.menu } else { m.tabs }.min(h);
    let title = TabArea { x: 0, y: 0, width: w, height: title_h };
    // Window buttons win over everything else in a very narrow window.
    let button = caption.button.min(w / 3);
    let buttons = [3, 2, 1].map(|from_right| TabArea {
        x: w - from_right * button,
        y: 0,
        width: button,
        height: if button == 0 { 0 } else { title_h },
    });
    let lead = caption.lead.min(w - 3 * button);
    let grip = if caption.client { m.grip } else { 0 };
    let controls = TabArea { x: lead, width: (w - 3 * button - lead).saturating_sub(grip), ..title };
    let rest = h - title_h;
    let (menu, strip, body, status_h) = match tabs {
        TabLayout::Horizontal => {
            let menu_h = m.menu.min(rest);
            let status_h = m.status.min(rest - menu_h);
            let top = title_h + menu_h;
            (
                TabArea { x: 0, y: title_h, width: w, height: menu_h },
                controls,
                TabArea { x: 0, y: top, width: w, height: h - top - status_h },
                status_h,
            )
        }
        TabLayout::Vertical => {
            let side = m.side.min(w / 3);
            let status_h = m.status.min(rest);
            let content = rest - status_h;
            (
                controls,
                TabArea { x: 0, y: title_h, width: side, height: content },
                TabArea { x: side, y: title_h, width: w - side, height: content },
                status_h,
            )
        }
    };
    let status = TabArea { x: 0, y: h - status_h, width: w, height: status_h };
    Layout { title, buttons, menu, strip, body, status }
}

/// Inset of the close button from the right slot edge, keeping it centred
/// vertically in a horizontal tab.
fn close_inset(m: &Metrics, height: usize) -> usize {
    height.saturating_sub(m.close) / 2
}

/// Natural width of a horizontal tab whose label is `label` pixels wide.
pub(super) fn tab_width(m: &Metrics, label: usize) -> usize {
    (m.md + label + m.md / 2 + m.close + close_inset(m, m.tabs)).clamp(m.tab_min, m.tab_max)
}

/// The + button directly after the last visible tab (and its page arrows);
/// empty when the strip has no room for it.
pub(super) fn plus_area(geometry: &TabGeometry, m: &Metrics, kind: TabLayout) -> TabArea {
    let strip = geometry.chrome;
    let last = geometry.slots.last().map(|slot| slot.area);
    let area = match kind {
        TabLayout::Horizontal => {
            let after = if geometry.next.width > 0 { Some(geometry.next) } else { last };
            TabArea { x: after.map_or(strip.x, |area| area.x + area.width), width: m.plus, ..strip }
        }
        TabLayout::Vertical => {
            TabArea { y: last.map_or(strip.y, |area| area.y + area.height), height: m.row.max(1), ..strip }
        }
    };
    let fits = area.x + area.width <= strip.x + strip.width && area.y + area.height <= strip.y + strip.height;
    if fits { area } else { TabArea::default() }
}

/// Builds the shared tab model from chrome metrics. `labels` holds the UI
/// text width of each session tab; `ch` is the editor row height, used only
/// for the text grid and scroll copies.
pub(super) fn tab_geometry(
    lay: &Layout,
    m: &Metrics,
    kind: TabLayout,
    ids: &[SessionDocumentId],
    active: Option<usize>,
    labels: &[usize],
    ch: usize,
) -> TabGeometry {
    let ch = ch.max(1);
    let strip = lay.strip;
    let total = ids.len();
    let mut geometry = TabGeometry {
        body: lay.body,
        chrome: strip,
        text: TabArea {
            x: lay.body.x,
            y: lay.body.y,
            width: lay.body.width.saturating_sub(m.bar),
            height: lay.body.height.saturating_sub(m.bar) / ch * ch,
        },
        previous: TabArea::default(),
        next: TabArea::default(),
        slots: Vec::new(),
        first: 0,
        capacity: 0,
        total,
        cell_height: ch,
    };
    let active = active.unwrap_or(0).min(total.saturating_sub(1));
    if total == 0 || strip.width == 0 || strip.height == 0 {
        return geometry;
    }
    match kind {
        TabLayout::Horizontal => {
            let natural: Vec<usize> = (0..total).map(|i| tab_width(m, labels.get(i).copied().unwrap_or(0))).collect();
            // In a very narrow window the active tab matters more than the + button.
            let plus = if strip.width < m.tab_min + 2 * m.nav + m.plus { 0 } else { m.plus };
            let room = strip.width - plus;
            let overflow = natural.iter().sum::<usize>() > room;
            let available = if overflow { room.saturating_sub(2 * m.nav) } else { room };
            if available == 0 {
                return geometry;
            }
            // Greedy pages; the active tab's page is shown in full.
            let (mut start, mut used, mut page) = (0, 0, None);
            for (index, width) in natural.iter().enumerate() {
                let width = (*width).min(available);
                if index > start && used + width > available {
                    if (start..index).contains(&active) {
                        page = Some(start..index);
                        break;
                    }
                    start = index;
                    used = 0;
                }
                used += width;
            }
            let page = page.unwrap_or(start..total);
            let mut x = strip.x;
            for index in page.clone().take(kwil_core_workspace::session::MAX_TABS) {
                let width = natural[index].min(available);
                let area = TabArea { x, y: strip.y, width, height: strip.height };
                let inset = close_inset(m, strip.height);
                let size = m.close.min(width).min(strip.height);
                let close = TabArea {
                    x: area.x + width.saturating_sub(inset + size),
                    y: area.y + (strip.height - size) / 2,
                    width: size,
                    height: size,
                };
                geometry.slots.push(TabSlot { document: ids[index], area, close, active: index == active });
                x += width;
            }
            geometry.first = page.start;
            geometry.capacity = geometry.slots.len();
            if overflow {
                let right = strip.x + room;
                let nav = m.nav.min(room / 2);
                geometry.previous = TabArea { x: right - 2 * nav, y: strip.y, width: nav, height: strip.height };
                geometry.next = TabArea { x: right - nav, y: strip.y, width: nav, height: strip.height };
            }
        }
        TabLayout::Vertical => {
            let row = m.row.max(1);
            // One row stays free for the + button.
            let room = strip.height.saturating_sub(row);
            let overflow = total.saturating_mul(row) > room;
            let nav = if overflow { row.min(room) } else { 0 };
            let capacity = ((room - nav) / row).min(kwil_core_workspace::session::MAX_TABS);
            if capacity == 0 {
                return geometry;
            }
            geometry.first = active / capacity * capacity;
            for (local, (index, id)) in ids.iter().enumerate().skip(geometry.first).take(capacity).enumerate() {
                let area = TabArea { x: strip.x, y: strip.y + nav + local * row, width: strip.width, height: row };
                let size = m.close.min(row).min(strip.width);
                let inset = close_inset(m, row);
                let close = TabArea {
                    x: area.x + strip.width.saturating_sub(inset + size),
                    y: area.y + (row - size) / 2,
                    width: size,
                    height: size,
                };
                geometry.slots.push(TabSlot { document: *id, area, close, active: index == active });
            }
            geometry.capacity = geometry.slots.len();
            if overflow {
                let half = strip.width / 2;
                geometry.previous = TabArea { x: strip.x, y: strip.y, width: half, height: nav };
                geometry.next = TabArea { x: strip.x + half, y: strip.y, width: strip.width - half, height: nav };
            }
        }
    }
    geometry
}

/// Pages can hold different tab counts, so page arrows activate the tab that
/// borders the current page instead of jumping by this page's capacity.
pub(super) fn resolve_page(geometry: &TabGeometry, action: TabAction, ids: &[SessionDocumentId]) -> Option<TabAction> {
    match action {
        TabAction::PreviousPage => {
            geometry.first.checked_sub(1).and_then(|i| ids.get(i)).map(|id| TabAction::Activate(*id))
        }
        TabAction::NextPage => ids.get(geometry.first + geometry.capacity).map(|id| TabAction::Activate(*id)),
        other => Some(other),
    }
}

/// What the pointer is over; hover changes damage only chrome and status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Hover {
    #[default]
    None,
    Title(usize),
    Tab(usize),
    Close(usize),
    Previous,
    Next,
    NewTab,
    Status(usize),
    CompareToggle(compare_ui::Toggle),
    VerticalThumb,
    HorizontalThumb,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Segment {
    pub text: String,
    pub command: Option<&'static str>,
    pub warn: bool,
}

pub(super) fn language_segment(status: kwil_view_model::language_selection::LanguageStatus) -> Segment {
    Segment { text: status.display_name().into(), command: Some("file.setType"), warn: false }
}

/// Caret position and how much is selected: "Ln 6, Col 15 (5 selected)".
fn position_text(editor: Option<&kwil_view_model::Editor>, (line, column): (u64, Option<u64>)) -> String {
    let line = line.saturating_add(1);
    let mut text = match column {
        Some(column) => format!("Ln {line}, Col {}", column.saturating_add(1)),
        None => format!("Ln {line}"),
    };
    let Some(editor) = editor else { return text };
    let cursors = editor.cursors().len();
    if cursors > 1 {
        text = format!("{cursors} cursors");
    }
    match editor.selection_size() {
        None => text,
        Some(kwil_view_model::SelectionSize::Characters(n)) => {
            format!("{text} ({} selected)", compare_ui::grouped(n as usize))
        }
        Some(kwil_view_model::SelectionSize::Bytes(n)) => {
            format!("{text} ({} selected)", kwil_core_commands::byte_size::approximate_size(n))
        }
    }
}

/// What the Tab key inserts, how the file is stored, and its line endings.
fn format_segments(view: &Workspace) -> Vec<Segment> {
    let Some(editor) = view.editor() else { return Vec::new() };
    let segment = |text: String, command| Segment { text, command: Some(command), warn: false };
    let indent = &editor.settings.editor;
    let unit = if indent.insert_spaces { "Spaces" } else { "Tabs" };
    let document = editor.document();
    let encoding = document.encoding.encoding().name();
    vec![
        segment(format!("{unit}: {}", indent.tab_size), "view.settings"),
        segment(if document.bom { format!("{encoding} BOM") } else { encoding.into() }, "file.setEncoding"),
        segment(document.line_ending.label().into(), "file.setLineEnding"),
    ]
}

/// Left notice plus right-aligned fields, left to right. Every field comes
/// from a typed accessor; file paths never pass through this text.
pub(super) fn status(view: &Workspace, zoom: u32) -> (String, Vec<Segment>) {
    // Columns far into a very long line are not counted while drawing; the
    // line number is still known.
    let line_only = || view.editor().and_then(|editor| editor.byte_position(editor.primary_cursor().head).ok());
    let position = view
        .status_position()
        .map(|(line, column)| (line, Some(column)))
        .or_else(|| line_only().map(|(line, _)| (line, None)));
    status_at(view, zoom, position)
}

/// `status` with the caret's zero-based line and, when it is known, column
/// supplied by the caller: a wrapped view knows them from its own page.
pub(super) fn status_at(view: &Workspace, zoom: u32, position: Option<(u64, Option<u64>)>) -> (String, Vec<Segment>) {
    let segment = |text: String, command, warn| Segment { text, command, warn };
    let mut segments = Vec::new();
    if let Some(recovery) = view.recovery_notice() {
        segments.push(segment(recovery.to_owned(), None, true));
    }
    if let Some(badge) = view.editor().and_then(|editor| editor.document().compression.badge()) {
        segments.push(segment(badge.into(), None, false));
    }
    if zoom != 100 {
        segments.push(segment(format!("Zoom {zoom}%"), Some("view.zoomReset"), false));
    }
    if let Some(percent) = view.indexing_percent() {
        segments.push(segment(format!("Indexing {percent}%"), None, false));
    } else if let Some(lines) = view.line_count() {
        let unit = if lines == 1 { "line" } else { "lines" };
        segments.push(segment(format!("{} {unit}", compare_ui::grouped(lines as usize)), None, false));
    }
    if let Some(position) = position {
        segments.push(segment(position_text(view.editor(), position), Some("navigation.goToLine"), false));
    }
    segments.extend(format_segments(view));
    // The prompt card already shows what is being typed; errors still show here.
    let notice = if view.notice_echoes_prompt() { String::new() } else { view.notice().to_owned() };
    (notice, segments)
}

/// Window title: name, folder and dirty marker; the full path lives here
/// instead of the status bar.
pub(super) fn window_title(view: &Workspace) -> String {
    let active = view.active_id();
    let Some(tab) = view.session().tabs().iter().find(|tab| tab.id == active) else { return "Kwil".into() };
    let title = view.tab_title(active);
    let (dirty, name) = match title.strip_prefix("* ") {
        Some(name) if view.editor().is_some_and(|e| e.document().is_dirty()) || tab.revision != tab.saved_revision => {
            (true, name.to_owned())
        }
        _ => (false, title),
    };
    let folder =
        tab.path.as_ref().or(tab.recovery_path.as_ref()).and_then(|p| p.parent()).map(|p| p.display().to_string());
    let mark = if dirty { "\u{25CF} " } else { "" };
    match folder.filter(|f| !f.is_empty()) {
        Some(folder) => format!("{mark}{name} - {folder} - Kwil"),
        None => format!("{mark}{name} - Kwil"),
    }
}

/// `role` pushed further from `base` along the same direction: the offset
/// grows 2.5 times, scaled down evenly so no channel leaves 0..=255. Keeping
/// the direction keeps the hue (a per-channel clamp would turn orange into
/// yellow). A changed word is its diff line's colour, only stronger.
pub(super) fn emphasize(base: u32, role: u32) -> u32 {
    let parts = |v: u32| [16u32, 8, 0].map(|shift| f32::from((v >> shift) as u8));
    let (b, r) = (parts(base), parts(role));
    let mut t = 2.5_f32;
    for i in 0..3 {
        let d = r[i] - b[i];
        if d > 0.0 {
            t = t.min((255.0 - b[i]) / d);
        } else if d < 0.0 {
            t = t.min(b[i] / -d);
        }
    }
    let t = t.max(1.0);
    (0..3).fold(0, |acc, i| (acc << 8) | (b[i] + (r[i] - b[i]) * t).round().clamp(0.0, 255.0) as u32)
}

pub(super) fn mix(bg: u32, fg: u32, amount: u8) -> u32 {
    crate::canvas::blend(bg, fg, amount)
}

/// Draws the status bar and returns clickable field rectangles.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_status(
    pixels: &mut [u32],
    stride: usize,
    area: TabArea,
    font: Option<&mut font::UiFont>,
    theme: &kwil_core_commands::theme::Theme,
    m: &Metrics,
    notice: &str,
    segments: &[Segment],
    hover: Hover,
) -> Vec<(Rect, usize, &'static str)> {
    use kwil_core_commands::theme::UiRole;
    let bg = theme_ui::rgb(theme, UiRole::StatusBackground);
    let fg = theme_ui::rgb(theme, UiRole::StatusForeground);
    let border = theme_ui::rgb(theme, UiRole::Border);
    let rect = tabs::rect(area);
    Canvas::new(pixels, stride).fill(rect, bg);
    // Crisp 1px hairline separating the status bar from the editor body above.
    Canvas::new(pixels, stride)
        .fill(Rect { x: rect.x, y: rect.y, w: rect.w, h: m.line.min(rect.h) }, mix(bg, border, 0xa0));
    let mut hits = Vec::new();
    let Some(font) = font else { return hits };
    let font = font.small();
    if area.height == 0 {
        return hits;
    }
    let baseline = font.baseline(area.y, area.height);
    let field_pad = m.dip(tok::SM);
    let div_pad = m.dip(6.0).min(area.height / 4);
    let div_color = mix(bg, border, 0x90);
    let mut right = area.x + area.width.saturating_sub(m.md / 2);
    for (drawn, (index, segment)) in segments.iter().enumerate().rev().enumerate() {
        let dropdown = matches!(segment.command, Some("file.setType" | "file.setLineEnding" | "file.setEncoding"));
        let arrow = if dropdown { m.dip(tok::LG) } else { 0 };
        let width = font.width(&segment.text) + 2 * field_pad + arrow;
        let sep_extra = if drawn > 0 { m.line } else { 0 };
        if width + sep_extra + m.md > right.saturating_sub(area.x) {
            break;
        }
        if drawn > 0 {
            let div_x = right.saturating_sub(m.line);
            Canvas::new(pixels, stride).fill(
                Rect { x: div_x, y: area.y + div_pad, w: m.line, h: area.height.saturating_sub(2 * div_pad) },
                div_color,
            );
            right = div_x;
        }
        let field = Rect { x: right - width, y: area.y, w: width, h: area.height };
        if let Some(command) = segment.command {
            if hover == Hover::Status(index) {
                let inset = m.inset.min(area.height / 4);
                Canvas::new(pixels, stride).round_rect(
                    Rect { x: field.x, y: field.y + inset, w: field.w, h: field.h - 2 * inset },
                    m.radius,
                    hover_color(bg, fg),
                );
            }
            hits.push((field, index, command));
        }
        let color = if segment.warn { theme_ui::rgb(theme, UiRole::Error) } else { fg };
        font.draw(pixels, stride, rect, field.x + field_pad, baseline, &segment.text, color);
        if dropdown {
            icons::draw(
                pixels,
                stride,
                icons::Icon::Down,
                ((field.x + field.w - field_pad - arrow / 2) as f32, (field.y + field.h / 2) as f32),
                m.dip(14.0),
                color,
            );
        }
        right = field.x;
    }
    if !notice.is_empty() {
        let left = area.x + m.md;
        let room = right.saturating_sub(left + m.md);
        let text = font.fit(notice, room);
        font.draw(pixels, stride, rect, left, baseline, &text, fg);
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(tabs: usize) -> Workspace {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        for _ in 1..tabs {
            workspace.file_command("file.new").unwrap();
        }
        workspace
    }

    fn ids(workspace: &Workspace) -> Vec<SessionDocumentId> {
        workspace.session().tabs().iter().map(|tab| tab.id).collect()
    }

    #[test]
    fn editor_zoom_changes_only_the_text_grid_never_menu_tabs_or_status() {
        let workspace = workspace(3);
        let ids = ids(&workspace);
        for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let m = Metrics::new(scale);
                let lay = layout((1600, 1000), &m, kind);
                let labels = [80, 120, 60];
                // Zoomed out, default and zoomed in editor rows.
                let geometries: Vec<_> =
                    [9, 20, 61].map(|ch| tab_geometry(&lay, &m, kind, &ids, Some(1), &labels, ch)).into();
                for (geometry, ch) in geometries.iter().zip([9, 20, 61]) {
                    assert_eq!(geometry.chrome, geometries[0].chrome);
                    assert_eq!(geometry.body, geometries[0].body);
                    assert_eq!(geometry.slots, geometries[0].slots);
                    assert_eq!(geometry.text.height % ch, 0, "text rows are whole editor rows");
                    assert_eq!(geometry.cell_height, ch, "scroll copies move whole editor rows");
                    let (source, target) = geometry.scroll_copy(1).unwrap();
                    assert_eq!(source.y - target.y, ch);
                }
                // Chrome is comfortable in logical pixels at every scale.
                let dip = |px: usize| px as f64 / scale;
                assert!((28.0..=32.0).contains(&dip(lay.menu.height)), "menu {} at {scale}", lay.menu.height);
                assert!((24.0..=28.0).contains(&dip(lay.status.height)), "status {} at {scale}", lay.status.height);
                if kind == TabLayout::Horizontal {
                    assert!((32.0..=36.0).contains(&dip(lay.strip.height)), "tabs {} at {scale}", lay.strip.height);
                    assert_eq!(lay.menu.y, lay.strip.y + lay.strip.height, "the menu row follows the tabs");
                    assert_eq!(lay.body.y, lay.menu.y + lay.menu.height);
                } else {
                    assert_eq!(lay.body.y, lay.menu.height, "vertical tabs need one row only");
                }
                assert_eq!(lay.status.y + lay.status.height, 1000);
                assert_eq!(lay.title.y, 0);
            }
        }
    }

    #[test]
    fn active_tab_is_always_visible_and_page_arrows_reach_every_tab() {
        let workspace = workspace(40);
        let ids = ids(&workspace);
        let m = Metrics::new(1.5);
        let lay = layout((1200, 800), &m, TabLayout::Horizontal);
        // Mixed label widths make pages hold different tab counts.
        let labels: Vec<usize> = (0..40).map(|i| [40, 300, 120, 500][i % 4]).collect();
        let mut seen = std::collections::HashSet::new();
        let mut active = 0;
        for _ in 0..40 {
            let geometry = tab_geometry(&lay, &m, TabLayout::Horizontal, &ids, Some(active), &labels, 20);
            let slot = geometry.slots.iter().find(|slot| slot.active).expect("active tab is on the visible page");
            assert_eq!(slot.document, ids[active]);
            let right = geometry.previous.x;
            for pair in geometry.slots.windows(2) {
                assert_eq!(pair[0].area.x + pair[0].area.width, pair[1].area.x, "slots abut without overlap");
            }
            for slot in &geometry.slots {
                assert!(slot.area.x + slot.area.width <= right, "slots never run under the page arrows");
                assert!(slot.area.width >= m.tab_min.min(right));
                let close = slot.close;
                assert!(close.x >= slot.area.x && close.x + close.width <= slot.area.x + slot.area.width);
                assert!(close.width >= m.dip(18.0), "close target stays a real button");
                assert_eq!(
                    geometry.hit(close.x + close.width / 2, close.y + close.height / 2),
                    Some(TabAction::Close(slot.document))
                );
                assert_eq!(geometry.hit(slot.area.x + 2, slot.area.y + 2), Some(TabAction::Activate(slot.document)));
                seen.insert(slot.document);
            }
            let next = geometry.hit(geometry.next.x + 2, geometry.next.y + 2);
            let Some(TabAction::Activate(id)) = next.and_then(|action| resolve_page(&geometry, action, &ids)) else {
                break;
            };
            assert_eq!(ids.iter().position(|candidate| *candidate == id), Some(geometry.first + geometry.capacity));
            // Previous from the new page returns to the last tab of this page.
            let following =
                tab_geometry(&lay, &m, TabLayout::Horizontal, &ids, ids.iter().position(|c| *c == id), &labels, 20);
            let back = following.hit(following.previous.x + 2, following.previous.y + 2).unwrap();
            assert_eq!(
                resolve_page(&following, back, &ids),
                Some(TabAction::Activate(ids[geometry.first + geometry.capacity - 1]))
            );
            active = ids.iter().position(|candidate| *candidate == id).unwrap();
        }
        assert_eq!(seen.len(), 40, "every tab is reachable through the page arrows");
    }

    #[test]
    fn status_shows_fields_and_notice_but_never_the_full_path() {
        let mut workspace = workspace(1);
        workspace
            .execute("edit.insert", &CommandArgs { text: Some("one\ntwo".into()), ..Default::default() }, 1)
            .unwrap();
        workspace.set_notice("Saved  |  but with a pipe".into());
        let (notice, segments) = status(&workspace, 100);
        assert_eq!(notice, "Saved  |  but with a pipe");
        assert!(segments.iter().any(|s| s.text == "Ln 2, Col 4" && s.command == Some("navigation.goToLine")));
        assert!(!segments.iter().any(|s| s.text.starts_with("Zoom")), "default zoom stays quiet");
        let (_, zoomed) = status(&workspace, 121);
        assert!(zoomed.iter().any(|s| s.text == "Zoom 121%" && s.command == Some("view.zoomReset")));
        workspace.set_notice(String::new());
        let (notice, _) = status(&workspace, 100);
        assert!(notice.is_empty(), "no notice means an empty left side, not a path dump");
    }

    #[test]
    fn status_fields_come_from_typed_accessors_not_display_text() {
        // Untrusted text (a notice here; a path like `a  |  b.txt` the same way)
        // that looks like status fields must never become fields or warnings.
        let mut workspace = workspace(1);
        workspace.execute("edit.insert", &CommandArgs { text: Some("x".into()), ..Default::default() }, 1).unwrap();
        for text in ["7 lines  |  Ln 9, Col 9", "Recovery pending", "~ indexing 42%", "a  |  b.txt"] {
            workspace.set_notice(text.into());
            let (notice, segments) = status(&workspace, 100);
            assert_eq!(notice, text, "the whole notice stays a notice");
            let fields: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(
                fields,
                ["1 line", "Ln 1, Col 2", "Spaces: 4", "UTF-8", "LF"],
                "fields reflect the document only"
            );
            assert!(segments.iter().all(|s| !s.warn), "no forged recovery warning");
        }
    }

    #[test]
    fn an_open_prompt_hides_its_echo_but_never_its_errors() {
        let mut workspace = workspace(1);
        workspace.file_command("file.openFolder").unwrap();
        assert!(!workspace.notice().is_empty() && status(&workspace, 100).0.is_empty(), "the card shows the prompt");
        workspace.file_prompt_mut().unwrap().text = "relative/path".into();
        let error = workspace.submit_file_prompt().unwrap_err().to_string();
        workspace.set_notice(error.clone());
        assert!(workspace.file_prompt().is_some(), "the prompt stays open for a correction");
        assert_eq!(status(&workspace, 100).0, error);
    }

    #[test]
    fn far_into_a_long_line_of_a_file_the_line_is_right_and_the_column_left_out() {
        let path = std::env::temp_dir().join(format!("kwil-status-long-line-{}.txt", std::process::id()));
        std::fs::write(&path, format!("short\n{}\n", "x".repeat(200 << 10))).unwrap();
        let file = kwil_core_workspace::open_for_editing(&path).unwrap();
        file.build_index(1).unwrap();
        let mut workspace = Workspace::new(View::new(Some((path.clone(), file)))).unwrap();
        let caret = kwil_view_model::Cursor::caret(150 << 10);
        workspace.editor_mut().unwrap().set_cursors(vec![caret], 0).unwrap();
        let (_, segments) = status(&workspace, 100);
        let position = segments.iter().find(|s| s.command == Some("navigation.goToLine")).unwrap();
        assert_eq!(position.text, "Ln 2");
        drop(workspace);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn position_field_counts_selected_text_and_cursors() {
        let mut workspace = workspace(1);
        let text = "Grüße\r\n日本語\r\nend";
        workspace.execute("edit.insert", &CommandArgs { text: Some(text.into()), ..Default::default() }, 1).unwrap();
        let field = |workspace: &Workspace| {
            let (_, segments) = status(workspace, 100);
            segments.into_iter().find(|s| s.command == Some("navigation.goToLine")).unwrap().text
        };
        let cursor = |anchor, head| kwil_view_model::Cursor { anchor, head, desired_column: None };
        let first_line = "Grüße\r\n".len() as u64;
        workspace.editor_mut().unwrap().set_cursors(vec![cursor(0, first_line)], 0).unwrap();
        assert_eq!(field(&workspace), "Ln 2, Col 1 (6 selected)", "characters, with a line break as one");
        workspace.editor_mut().unwrap().set_cursors(vec![cursor(0, 1), cursor(first_line, first_line + 3)], 0).unwrap();
        assert_eq!(field(&workspace), "2 cursors (2 selected)");
        let big = "x".repeat(2 << 20);
        workspace.execute("edit.selectAll", &CommandArgs::default(), 1).unwrap();
        workspace.execute("edit.insert", &CommandArgs { text: Some(big), ..Default::default() }, 1).unwrap();
        workspace.execute("edit.selectAll", &CommandArgs::default(), 1).unwrap();
        assert_eq!(field(&workspace), "Ln 1 (2 MB selected)", "neither the far column nor the characters are counted");
        assert_eq!(position_text(None, (6, None)), "Ln 7", "an unknown column is left out, not invented");
    }

    #[test]
    fn primitives_stay_inside_the_buffer_and_target() {
        let (w, h) = (40, 30);
        let mut pixels = vec![0; w * h];
        Canvas::new(&mut pixels, w).round_rect(Rect { x: 30, y: 20, w: 30, h: 30 }, 6, 0xffffff);
        Canvas::new(&mut pixels, w).line((-10.0, -10.0), (100.0, 100.0), 3.0, 0xffffff);
        Canvas::new(&mut pixels, w).disc((39.0, 29.0), 8.0, 0xffffff);
        let mut pixels = vec![0; w * h];
        Canvas::new(&mut pixels, w).round_rect(Rect { x: 4, y: 4, w: 20, h: 10 }, 5, 0xffffff);
        assert_eq!(pixels[9 * w + 14], 0xffffff, "interior is solid");
        assert_eq!(pixels[4 * w + 4], 0, "corner is rounded off");
        assert_eq!(pixels[3 * w + 14], 0, "nothing outside the rectangle");
    }

    #[test]
    fn vertical_tab_close_inset_matches_horizontal_helper() {
        let m = Metrics::new(1.5);
        let lay = layout((1200, 800), &m, TabLayout::Vertical);
        let ids = [SessionDocumentId(0)];
        let geom = tab_geometry(&lay, &m, TabLayout::Vertical, &ids, Some(0), &[80], 20);
        let slot = &geom.slots[0];
        let right_inset = (slot.area.x + slot.area.width) - (slot.close.x + slot.close.width);
        let top_inset = slot.close.y - slot.area.y;
        assert_eq!(right_inset, close_inset(&m, slot.area.height));
        assert_eq!(top_inset, (slot.area.height - slot.close.height) / 2);
    }
}
