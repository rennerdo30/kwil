//! Title row: which part of it is a window control, a Kwil control or free space.
//! Only plain geometry lives here, so every rule is tested on every platform; the
//! native frame (`platform::Native`) asks this map and never the App.
use super::*;
use crate::canvas::Canvas;
use chrome::Metrics;
use kwil_view_model::TabArea;

/// The red Windows uses for a close button under the pointer, in every theme.
const CLOSE_HOVER: u32 = 0xc42b1c;
const CLOSE_GLYPH: u32 = 0xffffff;
/// Window buttons of an inactive window keep this much of their colour.
const INACTIVE: u8 = 0x80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Minimize,
    Maximize,
    Close,
}

pub(super) const BUTTONS: [Button; 3] = [Button::Minimize, Button::Maximize, Button::Close];

/// How the window frame looks right now; part of the drawn frame, so a change
/// repaints the title row and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct State {
    pub hot: Option<Button>,
    pub pressed: Option<Button>,
    pub active: bool,
    pub maximized: bool,
    pub contrast: Option<Contrast>,
}

impl Default for State {
    fn default() -> Self {
        Self { hot: None, pressed: None, active: true, maximized: false, contrast: None }
    }
}

/// System colours of a Windows high-contrast theme.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Contrast {
    pub background: u32,
    pub text: u32,
    pub highlight: u32,
    pub highlight_text: u32,
}

/// What the window system should treat a point as.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// Kwil handles the pointer: tabs, menus, tools, open cards, the editor.
    Client,
    /// Free space: drag, double click, window menu.
    Caption,
    Button(Button),
    Top,
    TopLeft,
    TopRight,
}

/// Resize zones along the top edge; `None` while maximised.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Edge {
    /// Zone height over free space, as wide as the native frame.
    pub free: usize,
    /// Zone height over a control, small enough to leave the control usable.
    pub control: usize,
}

/// Last drawn title row in client pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Map {
    pub title: TabArea,
    pub buttons: [TabArea; 3],
    /// Everything in the row that takes clicks itself, and cards drawn over it.
    pub controls: Vec<TabArea>,
}

impl Map {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn part(&self, (x, y): (i32, i32), edge: Option<Edge>) -> Part {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else { return Part::Client };
        if !self.title.contains(x, y) {
            return Part::Client;
        }
        let button = BUTTONS.iter().zip(&self.buttons).find(|(_, area)| area.contains(x, y)).map(|(button, _)| *button);
        let control = self.controls.iter().any(|area| area.contains(x, y));
        if let Some(edge) = edge {
            let zone = if button.is_some() || control { edge.control } else { edge.free };
            if y < zone {
                let right = self.title.x + self.title.width;
                return if x < edge.free {
                    Part::TopLeft
                } else if x + edge.free >= right {
                    Part::TopRight
                } else {
                    Part::Top
                };
            }
        }
        // An open card may cover the row, but never the window buttons.
        match (button, control) {
            (Some(button), _) => Part::Button(button),
            (None, true) => Part::Client,
            (None, false) => Part::Caption,
        }
    }

    /// Free space in the title row, for systems without native hit codes.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn free(&self, (x, y): (usize, usize)) -> bool {
        self.title.contains(x, y) && !self.controls.iter().any(|area| area.contains(x, y))
    }
}

/// The three window buttons, on the colours of the title row.
pub(super) fn draw_buttons(
    buttons: &[TabArea; 3],
    state: State,
    pixels: &mut [u32],
    stride: usize,
    bg: u32,
    fg: u32,
    m: &Metrics,
) {
    for (button, area) in BUTTONS.iter().zip(buttons) {
        if area.width == 0 || area.height == 0 {
            continue;
        }
        let pressed = state.pressed == Some(*button);
        let hot = state.hot == Some(*button);
        let rest = if state.active { fg } else { chrome::mix(bg, fg, INACTIVE) };
        let (fill, glyph) = match (state.contrast, *button) {
            (Some(system), _) if hot || pressed => (Some(system.highlight), system.highlight_text),
            (Some(system), _) => (Some(system.background), system.text),
            (None, Button::Close) if pressed => (Some(chrome::pressed_color(CLOSE_HOVER, CLOSE_GLYPH)), CLOSE_GLYPH),
            (None, Button::Close) if hot => (Some(CLOSE_HOVER), CLOSE_GLYPH),
            (None, _) if pressed => (Some(chrome::pressed_color(bg, fg)), fg),
            (None, _) if hot => (Some(chrome::hover_color(bg, fg)), fg),
            (None, _) => (None, rest),
        };
        let r = tabs::rect(*area);
        if let Some(fill) = fill {
            Canvas::new(pixels, stride).fill(r, fill);
        }
        let icon = match button {
            Button::Minimize => icons::Icon::Minimize,
            Button::Maximize if state.maximized => icons::Icon::Restore,
            Button::Maximize => icons::Icon::Maximize,
            Button::Close => icons::Icon::Close,
        };
        let center = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
        icons::draw(pixels, stride, icon, center, m.dip(chrome::tok::LG).min(r.w), glyph);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrome::Caption;
    use kwil_core_commands::settings::TabLayout;

    const SCALES: [f64; 3] = [1.0, 1.5, 2.0];
    const LEAD: f64 = 38.0;
    const BUTTON: f64 = 44.0;

    fn windows(scale: f64) -> Metrics {
        let m = Metrics::new(scale);
        Metrics { caption: Caption { client: true, lead: m.dip(LEAD), button: m.dip(BUTTON) }, ..m }
    }

    fn edge(m: &Metrics) -> Edge {
        Edge { free: m.dip(8.0), control: m.xs }
    }

    fn center(area: TabArea) -> (i32, i32) {
        ((area.x + area.width / 2) as i32, (area.y + area.height / 2) as i32)
    }

    fn map(m: &Metrics, tabs: usize, size: (usize, usize), kind: TabLayout) -> (Map, tabs::Frame) {
        let mut workspace = Workspace::new(View::new(None)).unwrap();
        for _ in 1..tabs {
            workspace.file_command("file.new").unwrap();
        }
        let layout = chrome::layout(size, m, kind);
        let frame = tabs::frame(&workspace, layout, m, 18, kind, None, chrome::Hover::None, State::default());
        (frame.title_map(&[], &[]), frame)
    }

    #[test]
    fn every_part_of_the_title_row_has_its_own_hit_code_at_every_scale() {
        for scale in SCALES {
            let m = windows(scale);
            let (map, frame) = map(&m, 3, (m.dip(1200.0), m.dip(800.0)), TabLayout::Horizontal);
            for (button, area) in BUTTONS.iter().zip(&map.buttons) {
                assert_eq!(map.part(center(*area), Some(edge(&m))), Part::Button(*button), "at {scale}");
            }
            assert_eq!(map.buttons[2].x + map.buttons[2].width, m.dip(1200.0), "close touches the window edge");
            for slot in &frame.geometry.slots {
                assert_eq!(map.part(center(slot.area), Some(edge(&m))), Part::Client);
                assert_eq!(map.part(center(slot.close), Some(edge(&m))), Part::Client);
            }
            assert_eq!(map.part(center(frame.plus), Some(edge(&m))), Part::Client, "+ is a control");
            let free = ((frame.plus.x + frame.plus.width + map.buttons[0].x) / 2) as i32;
            assert_eq!(map.part((free, m.tabs as i32 / 2), Some(edge(&m))), Part::Caption);
            assert_eq!(map.part((m.dip(LEAD) as i32 / 2, m.tabs as i32 / 2), Some(edge(&m))), Part::Caption, "logo");
            assert_eq!(map.part((free, m.tabs as i32), Some(edge(&m))), Part::Client, "the menu row is Kwil's");
        }
    }

    #[test]
    fn the_top_edge_resizes_a_normal_window_and_belongs_to_the_controls_when_maximised() {
        let m = windows(1.5);
        let width = m.dip(1200.0);
        let (map, frame) = map(&m, 2, (width, m.dip(800.0)), TabLayout::Horizontal);
        let free = (frame.plus.x + frame.plus.width + m.dip(20.0)) as i32;
        let tab = center(frame.geometry.slots[0].area).0;
        let zones = edge(&m);
        assert_eq!(map.part((free, zones.free as i32 - 1), Some(zones)), Part::Top);
        assert_eq!(map.part((free, zones.free as i32), Some(zones)), Part::Caption);
        assert_eq!(map.part((tab, zones.control as i32 - 1), Some(zones)), Part::Top);
        assert_eq!(map.part((tab, zones.control as i32), Some(zones)), Part::Client);
        assert_eq!(map.part((0, 0), Some(zones)), Part::TopLeft);
        assert_eq!(map.part((width as i32 - 1, 0), Some(zones)), Part::TopRight);
        // Maximised: the outermost pixel row still reaches tabs and buttons.
        assert_eq!(map.part((free, 0), None), Part::Caption);
        assert_eq!(map.part((tab, 0), None), Part::Client);
        assert_eq!(map.part((width as i32 - 1, 0), None), Part::Button(Button::Close));
    }

    #[test]
    fn a_crowded_or_narrow_row_keeps_its_buttons_and_a_strip_to_drag() {
        for scale in SCALES {
            let m = windows(scale);
            for dip in [360.0, 500.0, 900.0] {
                let (map, frame) = map(&m, 20, (m.dip(dip), m.dip(400.0)), TabLayout::Horizontal);
                for (button, area) in BUTTONS.iter().zip(&map.buttons) {
                    assert_eq!(map.part(center(*area), None), Part::Button(*button), "{dip} at {scale}");
                }
                let right = map.controls.iter().map(|area| area.x + area.width).max().unwrap();
                assert!(map.buttons[0].x >= right + m.dip(chrome::tok::GRIP), "free strip at {dip} x{scale}");
                assert_eq!(map.part((right as i32 + 1, m.tabs as i32 / 2), None), Part::Caption);
                assert!(frame.geometry.slots.iter().any(|slot| slot.active), "the active tab stays visible");
            }
        }
    }

    #[test]
    fn tiny_windows_never_underflow_or_place_controls_outside() {
        let m = windows(2.0);
        for width in [0, 1, 7, 60, 200, 270] {
            for height in [0, 1, 30, 71, 90] {
                for kind in [TabLayout::Horizontal, TabLayout::Vertical] {
                    let (map, _) = map(&m, 4, (width, height), kind);
                    for area in map.controls.iter().chain(&map.buttons).filter(|area| area.width > 0) {
                        assert!(area.x + area.width <= width, "{width}x{height} {kind:?} {area:?}");
                        assert!(area.y + area.height <= height, "{width}x{height} {kind:?} {area:?}");
                    }
                    map.part((width as i32 - 1, 0), Some(edge(&m)));
                    map.part((-5, -5), Some(edge(&m)));
                }
            }
        }
    }

    #[test]
    fn vertical_tabs_put_the_menus_into_the_title_row() {
        let m = windows(1.0);
        let (_, frame) = map(&m, 3, (1200, 800), TabLayout::Vertical);
        let title = TabArea { x: frame.layout.menu.x, width: 60, ..frame.layout.menu };
        let tool = Rect { x: 900, y: 0, w: 30, h: frame.layout.menu.height };
        let map = frame.title_map(&[title], &[tool]);
        assert_eq!(frame.layout.menu.y, 0);
        assert_eq!(frame.layout.body.y, m.tabs, "one row above the text");
        assert_eq!(map.part(center(title), None), Part::Client);
        assert_eq!(map.part((910, 10), None), Part::Client);
        assert_eq!(map.part((600, 10), None), Part::Caption);
        assert_eq!(map.part(center(map.buttons[1]), None), Part::Button(Button::Maximize));
        let slot = frame.geometry.slots[0].area;
        assert!(slot.y >= m.tabs, "tabs start below the title row");
    }

    #[test]
    fn the_window_buttons_win_over_a_card_drawn_across_the_row() {
        let m = windows(1.0);
        let (mut map, _) = map(&m, 1, (900, 600), TabLayout::Horizontal);
        map.controls.push(TabArea { x: 400, y: 0, width: 500, height: 300 });
        assert_eq!(map.part((600, 20), None), Part::Client);
        assert_eq!(map.part((899, 20), None), Part::Button(Button::Close));
    }

    #[test]
    fn button_states_are_distinct_and_an_inactive_window_dims_them() {
        let m = windows(1.0);
        let (map, _) = map(&m, 1, (900, 600), TabLayout::Horizontal);
        let (bg, fg) = (0x101116, 0xe5e7eb);
        let paint = |state: State| {
            let mut pixels = vec![bg; 900 * m.tabs];
            draw_buttons(&map.buttons, state, &mut pixels, 900, bg, fg, &m);
            pixels
        };
        let at = |pixels: &[u32], area: TabArea| pixels[(area.y + 2) * 900 + area.x + 2];
        let [minimize, _, close] = map.buttons;
        let rest = paint(State::default());
        assert_eq!(at(&rest, minimize), bg);
        let hot = paint(State { hot: Some(Button::Minimize), ..Default::default() });
        let pressed =
            paint(State { hot: Some(Button::Minimize), pressed: Some(Button::Minimize), ..Default::default() });
        assert_ne!(at(&hot, minimize), bg);
        assert_ne!(at(&hot, minimize), at(&pressed, minimize));
        assert_eq!(at(&paint(State { hot: Some(Button::Close), ..Default::default() }), close), CLOSE_HOVER);
        assert_ne!(rest, paint(State { active: false, ..Default::default() }), "inactive glyphs are dimmed");
        assert_ne!(rest, paint(State { maximized: true, ..Default::default() }), "maximise becomes restore");
        let system = Contrast { background: 0, text: 0xffffff, highlight: 0x1aebff, highlight_text: 0 };
        let contrast = paint(State { hot: Some(Button::Close), contrast: Some(system), ..Default::default() });
        assert_eq!(at(&contrast, close), system.highlight, "high contrast uses the system highlight, not red");
    }
}
