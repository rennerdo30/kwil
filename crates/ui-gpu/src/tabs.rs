//! Tab strip over the shared tab model. Slot geometry comes from DPI chrome
//! metrics and UI text widths; the workspace still owns every tab action.
//! Editor drawing and glyph row coordinates remain relative to the body
//! framebuffer; only composition/copy uses window origins.
use super::*;
use crate::canvas::Canvas;
use chrome::{Hover, Metrics};
use kwil_core_commands::settings::TabLayout;
use kwil_view_model::{SessionDocumentId, TabArea, TabGeometry};

/// A pressed tab. It becomes a drag only after the pointer left the threshold,
/// so a click never reorders tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Drag {
    pub document: SessionDocumentId,
    origin: (usize, usize),
    /// Where the tab would go: before the tab with this index of the strip.
    pub drop: Option<usize>,
}

impl Drag {
    pub fn new(document: SessionDocumentId, origin: (usize, usize)) -> Self {
        Self { document, origin, drop: None }
    }

    /// Follows the pointer; true when the drop position changed.
    pub fn follow(&mut self, pointer: (usize, usize), frame: &Frame, threshold: usize) -> bool {
        let moved = pointer.0.abs_diff(self.origin.0).max(pointer.1.abs_diff(self.origin.1));
        if self.drop.is_none() && moved < threshold {
            return false;
        }
        let drop = Some(drop_at(frame, pointer));
        std::mem::replace(&mut self.drop, drop) != drop
    }
}

/// The gap between tabs nearest to the pointer, along the direction of the
/// strip. A page arrow stands for the nearest place on its page.
fn drop_at(frame: &Frame, (x, y): (usize, usize)) -> usize {
    let g = &frame.geometry;
    let end = g.first + g.slots.len();
    if g.first > 0 && g.previous.contains(x, y) {
        return g.first - 1;
    }
    if end < g.total && g.next.contains(x, y) {
        return end + 1;
    }
    let passed = |area: TabArea| match frame.kind {
        TabLayout::Horizontal => area.x + area.width / 2 <= x,
        TabLayout::Vertical => area.y + area.height / 2 <= y,
    };
    g.first + g.slots.iter().filter(|slot| passed(slot.area)).count()
}

/// Index a tab at `from` ends up with when it is dropped into the gap `drop`.
pub(super) fn landing(from: usize, drop: usize) -> usize {
    if drop > from { drop - 1 } else { drop }
}

/// Puts the dragged tab into its marked gap. Behind the previous-page arrow a
/// wide tab may find no room and would start the page it came from again, so it
/// moves on until it left the tabs it was shown with. Pages follow the active
/// tab; when another one took over during the drag, the gap alone counts.
pub(super) fn drop_tab(
    view: &mut Workspace,
    document: SessionDocumentId,
    drop: usize,
    mut shown: impl FnMut(&Workspace) -> TabGeometry,
) -> std::io::Result<()> {
    let Some(from) = ids(view).iter().position(|id| *id == document) else { return Ok(()) };
    let before = shown(view);
    let neighbour = before.slots.iter().map(|slot| slot.document).find(|id| *id != document);
    let mut to = landing(from, drop);
    view.tab_action(kwil_view_model::TabAction::Move(document, to), &before)?;
    while drop < before.first
        && view.active_id() == document
        && to > 0
        && neighbour.is_some_and(|id| shown(view).slots.iter().any(|slot| slot.document == id))
    {
        to -= 1;
        view.tab_action(kwil_view_model::TabAction::Move(document, to), &before)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub geometry: TabGeometry,
    /// Labels of the visible slots, without the workspace's dirty prefix.
    pub titles: Vec<String>,
    pub dirty: Vec<bool>,
    pub layout: chrome::Layout,
    pub hover: Hover,
    pub kind: TabLayout,
    /// The + button; empty when there is no room for it.
    pub plus: TabArea,
    pub title: titlebar::State,
    /// The dragged tab, once the drag has started.
    pub drag: Option<Drag>,
}

impl Frame {
    /// What each point of the title row belongs to, for the native frame.
    pub fn title_map(&self, menus: &[TabArea], tools: &[Rect]) -> titlebar::Map {
        let g = &self.geometry;
        let title = self.layout.title;
        let controls = g
            .slots
            .iter()
            .map(|slot| slot.area)
            .chain([g.previous, g.next, self.plus])
            .chain(menus.iter().copied())
            .chain(tools.iter().map(|tool| area(*tool)))
            .filter(|area| area.width > 0 && area.y < title.y + title.height)
            .collect();
        titlebar::Map { title, buttons: self.layout.buttons, controls }
    }
}

/// Background and text of the menu row: it belongs to the active tab above it,
/// or to the title row while tabs are vertical.
pub(super) fn menu_surface(theme: &kwil_core_commands::theme::Theme, kind: TabLayout) -> (u32, u32) {
    use kwil_core_commands::theme::UiRole;
    match kind {
        TabLayout::Horizontal => {
            let bg = theme_ui::rgb(theme, UiRole::ActiveTabBackground);
            (bg, chrome::mix(bg, theme_ui::rgb(theme, UiRole::ActiveTabForeground), 0xe0))
        }
        TabLayout::Vertical => {
            (theme_ui::rgb(theme, UiRole::TabBackground), theme_ui::rgb(theme, UiRole::TabForeground))
        }
    }
}

/// Session tab ids in strip order.
pub(super) fn ids(view: &Workspace) -> Vec<kwil_view_model::SessionDocumentId> {
    view.session().tabs().iter().map(|tab| tab.id).collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn frame(
    view: &Workspace,
    layout: chrome::Layout,
    m: &Metrics,
    ch: usize,
    kind: TabLayout,
    mut font: Option<&mut font::UiFont>,
    hover: Hover,
    title: titlebar::State,
) -> Frame {
    let tabs = view.session().tabs();
    // Same dirty rule as the workspace title, so the dot never disagrees with it.
    let dirty: Vec<bool> = tabs
        .iter()
        .map(|tab| {
            view.view(tab.id)
                .and_then(View::editor)
                .map_or(tab.revision != tab.saved_revision, |editor| editor.document().is_dirty())
        })
        .collect();
    let names: Vec<String> = tabs
        .iter()
        .zip(&dirty)
        .map(|(tab, dirty)| {
            let title = view.tab_title(tab.id);
            match title.strip_prefix("* ") {
                Some(name) if *dirty => name.to_owned(),
                _ => title,
            }
        })
        .collect();
    let s = desktop::Sizes::new(m);
    let labels: Vec<usize> = names
        .iter()
        .map(|name| match font.as_deref_mut() {
            // Only up to the widest tab matters; long names are never measured in full.
            Some(font) => font.small().measure(name, m.tab_max),
            None => name.chars().count() * m.dip(chrome::tok::SM),
        })
        .map(|width| width + s.xl)
        .collect();
    let ids: Vec<_> = tabs.iter().map(|tab| tab.id).collect();
    let active = ids.iter().position(|id| *id == view.active_id());
    let geometry = chrome::tab_geometry(&layout, m, kind, &ids, active, &labels, ch);
    let visible = geometry.first..geometry.first + geometry.slots.len();
    let plus = chrome::plus_area(&geometry, m, kind);
    Frame {
        titles: names[visible.clone()].to_vec(),
        dirty: dirty[visible].to_vec(),
        geometry,
        layout,
        hover,
        kind,
        plus,
        title,
        drag: None,
    }
}

pub(super) fn rect(area: TabArea) -> Rect {
    Rect { x: area.x, y: area.y, w: area.width, h: area.height }
}

pub(super) fn area(rect: Rect) -> TabArea {
    TabArea { x: rect.x, y: rect.y, width: rect.w, height: rect.h }
}

/// Which tab element is under the pointer.
pub(super) fn hover(frame: &Frame, x: usize, y: usize) -> Hover {
    let g = &frame.geometry;
    if g.first > 0 && g.previous.contains(x, y) {
        return Hover::Previous;
    }
    if g.first + g.capacity < g.total && g.next.contains(x, y) {
        return Hover::Next;
    }
    if frame.plus.contains(x, y) {
        return Hover::NewTab;
    }
    for (index, slot) in g.slots.iter().enumerate() {
        if slot.close.contains(x, y) {
            return Hover::Close(index);
        }
        if slot.area.contains(x, y) {
            return Hover::Tab(index);
        }
    }
    Hover::None
}

fn is_markdown_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdx")
}

pub(super) fn draw(
    frame: &Frame,
    pixels: &mut [u32],
    stride: usize,
    font: Option<&mut font::UiFont>,
    theme: &kwil_core_commands::theme::Theme,
    m: &Metrics,
) {
    use kwil_core_commands::theme::UiRole;
    let color = |role| theme_ui::rgb(theme, role);
    let (strip_bg, active_bg) = (color(UiRole::TabBackground), color(UiRole::ActiveTabBackground));
    let (fg, active_fg) = (color(UiRole::TabForeground), color(UiRole::ActiveTabForeground));
    let (accent, border) = (color(UiRole::Accent), color(UiRole::Border));
    let s = desktop::Sizes::new(m);
    let g = &frame.geometry;
    let horizontal = frame.kind == TabLayout::Horizontal;
    let title = rect(frame.layout.title);
    Canvas::new(pixels, stride).fill(title, strip_bg);
    if !horizontal {
        let strip = rect(g.chrome);
        let line = m.line.min(strip.w);
        let mut canvas = Canvas::new(pixels, stride);
        canvas.fill(strip, strip_bg);
        canvas.fill(Rect { x: strip.x + strip.w - line, w: line, ..strip }, chrome::mix(strip_bg, border, 0xa0));
        let line = m.line.min(title.h);
        canvas.fill(Rect { y: title.y + title.h - line, h: line, ..title }, chrome::mix(strip_bg, border, 0x80));
    }
    if m.caption.button > 0 {
        let edge = m.dip(chrome::tok::TEXT).min(m.caption.lead).min(title.h);
        let origin = (title.x + (m.caption.lead - edge) / 2, title.y + (title.h - edge) / 2);
        if origin.0 + edge <= frame.layout.buttons[0].x {
            desktop::blit_logo(pixels, stride, origin, edge);
        }
    }
    titlebar::draw_buttons(&frame.layout.buttons, frame.title, pixels, stride, strip_bg, fg, m);
    let mut font = font;
    for (index, (slot, title)) in g.slots.iter().zip(&frame.titles).enumerate() {
        let area = rect(slot.area);
        let hovered = matches!(frame.hover, Hover::Tab(i) | Hover::Close(i) if i == index);
        let bg = if slot.active {
            active_bg
        } else if hovered {
            chrome::hover_color(strip_bg, fg)
        } else {
            strip_bg
        };
        let dragged = frame.drag.is_some_and(|drag| drag.document == slot.document);
        let text_fg = if dragged {
            chrome::disabled_color(bg, if slot.active { active_fg } else { fg })
        } else if slot.active {
            active_fg
        } else if hovered {
            fg
        } else {
            chrome::mix(strip_bg, fg, 0xe8)
        };
        if horizontal {
            // A flat sheet that runs into the menu row below, under an accent
            // line; hovered tabs lift the same way without the line.
            Canvas::new(pixels, stride).fill(area, bg);
            if slot.active && !dragged {
                Canvas::new(pixels, stride).fill(Rect { h: m.indicator.min(area.h), ..area }, accent);
            }
        } else if slot.active || hovered {
            let pill = side_pill(area, m);
            Canvas::new(pixels, stride).round_rect(pill, m.radius, bg);
            if slot.active && !dragged {
                let h = area.h / 2;
                let bar = Rect { x: pill.x, y: area.y + (area.h - h) / 2, w: m.indicator, h };
                Canvas::new(pixels, stride).round_rect(bar, s.pill(m.indicator), accent);
            }
        }
        if !slot.active && horizontal && !hovered {
            // Quiet separators between inactive neighbours only.
            let next_active = g.slots.get(index + 1).is_some_and(|next| next.active);
            let next_hovered = matches!(frame.hover, Hover::Tab(i) | Hover::Close(i) if i == index + 1);
            if !next_active && !next_hovered {
                let inset = area.h / 4;
                Canvas::new(pixels, stride).fill(
                    Rect {
                        x: (area.x + area.w).saturating_sub(m.line),
                        y: area.y + inset,
                        w: m.line,
                        h: area.h - 2 * inset,
                    },
                    chrome::mix(strip_bg, border, 0x90),
                );
            }
        }
        let close = slot.close;
        let center_y = area.y + area.h / 2;
        if let Some(font) = font.as_deref_mut() {
            let font = font.small();
            let icon = if is_markdown_title(title) { icons::Icon::Markdown } else { icons::Icon::File };
            icons::draw(pixels, stride, icon, ((area.x + m.md + s.sm) as f32, center_y as f32), s.lg, text_fg);
            let left = area.x + m.md + s.xl;
            let room = close.x.saturating_sub(left + s.xs);
            let label = font.fit(title, room);
            let baseline = font.baseline(area.y, area.h);
            font.draw(pixels, stride, area, left, baseline, &label, text_fg);
        }
        let close_hovered = frame.hover == Hover::Close(index);
        let close_rect = rect(close);
        let close_center = (close_rect.x as f32 + close_rect.w as f32 / 2.0, center_y as f32);
        if frame.dirty.get(index).copied().unwrap_or(false) && !close_hovered {
            Canvas::new(pixels, stride).disc(close_center, m.dip(3.0) as f32, text_fg);
        } else if slot.active || hovered || close_hovered {
            if close_hovered {
                Canvas::new(pixels, stride).round_rect(close_rect, m.radius, chrome::pressed_color(bg, fg));
            }
            icons::draw(pixels, stride, icons::Icon::Close, close_center, s.lg, text_fg);
        }
    }
    // The accent marks where a dragged tab goes: a bar in a visible gap, or the
    // arrow of the neighbouring page.
    let gap = frame.drag.and_then(|drag| drag.drop);
    let page = g.first..=g.first + g.slots.len();
    if let Some(gap) = gap.filter(|gap| page.contains(gap)) {
        Canvas::new(pixels, stride).fill(drop_marker(frame, gap, m), accent);
    }
    for (area, enabled, left, hover) in
        [(g.previous, g.first > 0, true, Hover::Previous), (g.next, g.first + g.capacity < g.total, false, Hover::Next)]
    {
        if area.width == 0 || area.height == 0 {
            continue;
        }
        let r = rect(area);
        let target = gap.is_some_and(|gap| if left { gap < g.first } else { gap > *page.end() });
        if enabled && (frame.hover == hover || target) {
            let color = chrome::hover_color(strip_bg, fg);
            Canvas::new(pixels, stride).round_rect(strip_pill(r, m), m.radius, color);
        }
        let mark = if target {
            accent
        } else if enabled {
            fg
        } else {
            chrome::disabled_color(strip_bg, fg)
        };
        icons::draw(
            pixels,
            stride,
            if left { icons::Icon::Back } else { icons::Icon::Forward },
            ((area.x + area.width / 2) as f32, (area.y + area.height / 2) as f32),
            s.lg,
            mark,
        );
    }
    if frame.plus.width > 0 {
        let r = rect(frame.plus);
        if frame.hover == Hover::NewTab {
            let pill = if horizontal { strip_pill(r, m) } else { side_pill(r, m) };
            Canvas::new(pixels, stride).round_rect(pill, m.radius, chrome::hover_color(strip_bg, fg));
        }
        let x = if horizontal { r.x + r.w / 2 } else { r.x + m.md + s.sm };
        icons::draw(pixels, stride, icons::Icon::Plus, (x as f32, (r.y + r.h / 2) as f32), s.lg, fg);
    }
}

/// Accent bar in the gap where the dragged tab would go, inside the strip.
fn drop_marker(frame: &Frame, gap: usize, m: &Metrics) -> Rect {
    let g = &frame.geometry;
    let strip = rect(g.chrome);
    let index = gap.saturating_sub(g.first);
    let before = g.slots.get(index).map(|slot| rect(slot.area));
    let last = g.slots.last().map_or(strip, |slot| rect(slot.area));
    let width = m.indicator;
    let start = |at: usize, low: usize, high: usize| at.saturating_sub(width / 2).clamp(low, high.max(low));
    match frame.kind {
        TabLayout::Horizontal => {
            let x = start(before.map_or(last.x + last.w, |r| r.x), strip.x, (strip.x + strip.w).saturating_sub(width));
            Rect { x, y: strip.y, w: width.min(strip.w), h: strip.h }
        }
        TabLayout::Vertical => {
            let y = start(before.map_or(last.y + last.h, |r| r.y), strip.y, (strip.y + strip.h).saturating_sub(width));
            Rect { x: strip.x, y, w: strip.w, h: width.min(strip.h) }
        }
    }
}

/// Hover shape of a button in the horizontal strip.
fn strip_pill(r: Rect, m: &Metrics) -> Rect {
    let inset = m.xs.min(r.h / 4);
    Rect { x: r.x + inset / 2, y: r.y + inset, w: r.w.saturating_sub(inset), h: r.h.saturating_sub(2 * inset) }
}

/// Selection and hover shape of a row in the vertical strip.
fn side_pill(r: Rect, m: &Metrics) -> Rect {
    let inset = m.inset;
    Rect { x: r.x + inset, y: r.y + inset / 2, w: r.w.saturating_sub(2 * inset + m.line), h: r.h.saturating_sub(inset) }
}

pub(super) fn composite(
    source: &[u32],
    source_stride: usize,
    target: &mut [u32],
    target_stride: usize,
    origin: TabArea,
    area: Rect,
) {
    if area.w == 0 || area.h == 0 {
        return;
    }
    for row in area.y..area.y + area.h {
        let from = row * source_stride + area.x;
        let to = (origin.y + row) * target_stride + origin.x + area.x;
        target[to..to + area.w].copy_from_slice(&source[from..from + area.w]);
    }
}

pub(super) fn translated(area: Rect, origin: TabArea) -> Rect {
    Rect { x: area.x + origin.x, y: area.y + origin.y, ..area }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_composition_preserves_chrome_and_translates_only_damaged_rows() {
        let stride = 40;
        for origin in [TabArea { x: 0, y: 4, width: 40, height: 20 }, TabArea { x: 12, y: 0, width: 28, height: 24 }] {
            let mut target = vec![0xabcdef; stride * 28];
            let source = vec![0x123456; origin.width * origin.height];
            let row = Rect { x: 0, y: 4, w: origin.width, h: 2 };
            composite(&source, origin.width, &mut target, stride, origin, row);
            let damage = translated(row, origin);
            for y in 0..28 {
                for x in 0..stride {
                    let painted = x >= damage.x && x < damage.x + damage.w && y >= damage.y && y < damage.y + damage.h;
                    assert_eq!(target[y * stride + x], if painted { 0x123456 } else { 0xabcdef });
                }
            }
        }
    }

    /// WCAG relative contrast of two colours.
    fn contrast(a: u32, b: u32) -> f64 {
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

    #[test]
    fn the_active_tab_stands_out_and_all_tab_and_menu_text_is_readable_in_both_themes() {
        use kwil_core_commands::theme::{Scheme, Theme, UiRole};
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace.file_command("file.new").unwrap();
        let m = Metrics::new(1.0);
        for scheme in [Scheme::Dark, Scheme::Light] {
            let theme = Theme::builtin(scheme);
            let color = |role| theme_ui::rgb(&theme, role);
            let (strip, active) = (color(UiRole::TabBackground), color(UiRole::ActiveTabBackground));
            assert!(contrast(strip, active) >= 1.2, "{scheme:?} active surface {:.2}", contrast(strip, active));
            assert!(contrast(color(UiRole::Accent), strip) >= 3.0, "{scheme:?} accent line");
            let idle = chrome::mix(strip, color(UiRole::TabForeground), 0xe8);
            assert!(contrast(idle, strip) >= 4.5, "{scheme:?} idle tab text {:.2}", contrast(idle, strip));
            assert!(contrast(color(UiRole::ActiveTabForeground), active) >= 4.5, "{scheme:?} active tab text");
            for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
                let (bg, fg) = menu_surface(&theme, kind);
                assert!(contrast(bg, fg) >= 4.5, "{scheme:?} {kind:?} menu text {:.2}", contrast(bg, fg));
            }
            // The drawn tab has both: the accent line, then the active surface.
            let layout = chrome::layout((800, 600), &m, TabLayout::Horizontal);
            let frame = frame(&workspace, layout, &m, 18, TabLayout::Horizontal, None, Hover::None, Default::default());
            let mut pixels = vec![0; 800 * 600];
            draw(&frame, &mut pixels, 800, None, &theme, &m);
            let slot = frame.geometry.slots.iter().find(|slot| slot.active).unwrap().area;
            assert_eq!(pixels[slot.y * 800 + slot.x + 2], color(UiRole::Accent));
            assert_eq!(pixels[(slot.y + slot.height - 1) * 800 + slot.x + 2], active, "joins the menu row");
        }
    }

    #[test]
    fn hover_targets_match_the_hit_test_and_dirty_tabs_keep_their_name() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        workspace.file_command("file.new").unwrap();
        workspace.execute("edit.insert", &CommandArgs { text: Some("x".into()), ..Default::default() }, 1).unwrap();
        let m = Metrics::new(1.0);
        let layout = chrome::layout((1000, 700), &m, TabLayout::Horizontal);
        let frame = frame(&workspace, layout, &m, 18, TabLayout::Horizontal, None, Hover::None, Default::default());
        assert_eq!(frame.titles.len(), 2);
        assert!(frame.dirty[1] && !frame.titles[1].starts_with('*'), "dirty state is a dot, not a '* ' prefix");
        assert!(frame.titles.iter().all(|title| !title.contains("[x]")));
        for (index, slot) in frame.geometry.slots.iter().enumerate() {
            let (cx, cy) = (slot.close.x + slot.close.width / 2, slot.close.y + slot.close.height / 2);
            assert_eq!(hover(&frame, cx, cy), Hover::Close(index));
            assert_eq!(frame.geometry.hit(cx, cy), Some(kwil_view_model::TabAction::Close(slot.document)));
            assert_eq!(hover(&frame, slot.area.x + 3, cy), Hover::Tab(index));
        }
        assert_eq!(hover(&frame, frame.plus.x + 2, frame.plus.y + 2), Hover::NewTab);
        assert_eq!(frame.geometry.hit(frame.plus.x + 2, frame.plus.y + 2), None, "+ is not a tab");
        let last = frame.geometry.slots.last().unwrap().area;
        assert_eq!(frame.plus.x, last.x + last.width, "+ follows the last tab");
        assert_eq!(hover(&frame, 500, 400), Hover::None, "the editor body is not a tab target");
    }

    #[test]
    fn a_drag_needs_the_threshold_and_every_gap_of_both_strips_is_reachable() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        for _ in 0..3 {
            workspace.file_command("file.new").unwrap();
        }
        let ids = ids(&workspace);
        for scale in [1.0, 1.5, 2.0] {
            let m = Metrics::new(scale);
            for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
                let size = (m.dip(1200.0), m.dip(700.0));
                let layout = chrome::layout(size, &m, kind);
                let mut frame = frame(&workspace, layout, &m, 18, kind, None, Hover::None, Default::default());
                let slots: Vec<_> = frame.geometry.slots.iter().map(|slot| slot.area).collect();
                let press = (slots[1].x + 10, slots[1].y + 5);
                let mut drag = Drag::new(ids[1], press);
                assert!(!drag.follow((press.0 + m.xs - 1, press.1 + m.xs - 1), &frame, m.xs), "still a click");
                assert_eq!(drag.drop, None);
                assert!(drag.follow((press.0 + m.xs, press.1), &frame, m.xs), "{kind:?} at {scale} starts");
                for (index, area) in slots.iter().enumerate() {
                    // First quarter: the gap before this tab. Last quarter: after it.
                    for (quarter, gap) in [(1, index), (3, index + 1)] {
                        let at = match kind {
                            TabLayout::Horizontal => (area.x + area.width * quarter / 4, area.y + 3),
                            TabLayout::Vertical => (area.x + 3, area.y + area.height * quarter / 4),
                        };
                        drag.follow(at, &frame, m.xs);
                        assert_eq!(drag.drop, Some(gap), "{kind:?} tab {index} quarter {quarter}");
                        frame.drag = Some(drag);
                        let marker = drop_marker(&frame, gap, &m);
                        let strip = rect(frame.geometry.chrome);
                        assert!(marker.x >= strip.x && marker.x + marker.w <= strip.x + strip.w);
                        assert!(marker.y >= strip.y && marker.y + marker.h <= strip.y + strip.h);
                    }
                }
                // Back at the start it stays a drag and can still be dropped in place.
                drag.follow(press, &frame, m.xs);
                assert!(drag.drop.is_some());
            }
        }
    }

    #[test]
    fn a_page_arrow_takes_a_dragged_tab_to_the_neighbouring_page() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        for _ in 0..19 {
            workspace.file_command("file.new").unwrap();
        }
        let ids = ids(&workspace);
        let m = Metrics::new(1.0);
        for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
            workspace.activate(ids[10]);
            let shown = |workspace: &Workspace| {
                let layout = chrome::layout((600, 320), &m, kind);
                frame(workspace, layout, &m, 18, kind, None, Hover::None, Default::default())
            };
            let before = shown(&workspace);
            let g = &before.geometry;
            let page = g.first..g.first + g.slots.len();
            assert!(page.start > 0 && page.end < ids.len() && page.contains(&10), "{kind:?} shows a middle page");
            for (arrow, next) in [(g.previous, false), (g.next, true)] {
                let mut drag = Drag::new(ids[10], (0, 0));
                drag.follow((arrow.x + arrow.width / 2, arrow.y + arrow.height / 2), &before, m.xs);
                let to = landing(10, drag.drop.unwrap());
                assert_eq!(to, if next { page.end } else { page.start - 1 }, "{kind:?}");
                let geometry = before.geometry.clone();
                workspace.tab_action(kwil_view_model::TabAction::Move(ids[10], to), &geometry).unwrap();
                let after = shown(&workspace);
                assert!(after.geometry.slots.iter().any(|slot| slot.active), "the moved tab stays visible");
                workspace.tab_action(kwil_view_model::TabAction::Move(ids[10], 10), &geometry).unwrap();
            }
        }
    }

    #[test]
    fn a_wide_tab_dropped_on_the_previous_arrow_leaves_its_page() {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        for _ in 0..19 {
            workspace.file_command("file.new").unwrap();
        }
        let ids = ids(&workspace);
        let m = Metrics::new(1.0);
        let lay = chrome::layout((600, 320), &m, TabLayout::Horizontal);
        let wide = ids[10];
        let shown = |view: &Workspace| {
            let order = super::ids(view);
            let labels: Vec<usize> = order.iter().map(|id| if *id == wide { m.tab_max } else { 1 }).collect();
            let active = order.iter().position(|id| *id == view.active_id());
            chrome::tab_geometry(&lay, &m, TabLayout::Horizontal, &order, active, &labels, 18)
        };
        workspace.activate(wide);
        let before = shown(&workspace);
        let stayed: Vec<_> = before.slots.iter().map(|slot| slot.document).filter(|id| *id != wide).collect();
        assert!(before.first > 1 && !stayed.is_empty(), "a middle page shows the wide tab with others");
        drop_tab(&mut workspace, wide, before.first - 1, shown).unwrap();
        let after = shown(&workspace);
        assert!(after.slots.iter().any(|slot| slot.document == wide), "the moved tab stays visible");
        assert!(after.slots.iter().all(|slot| slot.document != stayed[0]), "it is on another page than before");
        let place = |view: &Workspace| super::ids(view).iter().position(|id| *id == wide).unwrap();
        assert!((before.first - 2..before.first).contains(&place(&workspace)), "and no further than the page before");
        assert_eq!(super::ids(&workspace).len(), ids.len());

        // Ctrl+Tab during the drag: the pages show another tab, so only the gap counts.
        workspace.tab_action(kwil_view_model::TabAction::Move(wide, 10), &before).unwrap();
        workspace.activate(stayed[0]);
        let before = shown(&workspace);
        drop_tab(&mut workspace, wide, before.first - 1, shown).unwrap();
        assert_eq!(place(&workspace), before.first - 1);
    }

    #[test]
    fn a_dropped_tab_lands_in_the_marked_gap() {
        let order = |from: usize, drop: usize| {
            let mut tabs = vec!['a', 'b', 'c', 'd'];
            let tab = tabs.remove(from);
            tabs.insert(landing(from, drop), tab);
            tabs.into_iter().collect::<String>()
        };
        assert_eq!(order(0, 2), "bacd", "between b and c");
        assert_eq!(order(0, 4), "bcda");
        assert_eq!(order(3, 0), "dabc");
        assert_eq!(order(2, 1), "acbd");
        assert_eq!((order(1, 1), order(1, 2)), ("abcd".into(), "abcd".into()), "both own edges change nothing");
    }

    #[test]
    fn markdown_tab_icon_matches_md_markdown_and_mdx() {
        for name in ["notes.md", "README.MD", "guide.markdown", "post.mdx", "PAGE.MDX"] {
            assert!(is_markdown_title(name), "{name} should use Icon::Markdown");
        }
        for name in ["notes.txt", "main.rs", "markdown", "md.rs"] {
            assert!(!is_markdown_title(name), "{name} should use Icon::File");
        }
    }
}
