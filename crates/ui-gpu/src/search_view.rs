//! Find and Replace in the current file: a small card at the top right of the
//! text. It is a visual adapter over `SearchPanel`: every click becomes one of
//! that panel's own `SearchInput`s. The widgets and the hit geometry are shared
//! with the docked folder search (`search_dock`).
use super::*;
use crate::canvas::Canvas;
use chrome::Metrics;
use desktop::{Colors, Field, Hits, Icon, Sizes, Style, inset};
use kwil_core_commands::theme::Theme;
use kwil_view_model::TabArea;
use kwil_view_model::search_panel::{SearchField, SearchInput, SearchMode, SearchPanel};
use kwil_view_model::search_results::ResultRow;
use kwil_view_model::search_session::{SearchKey, SearchSession};

const CARD_DIP: f64 = 580.0;
/// Below this width the toggles and the counter move to a line of their own.
const ONE_LINE_DIP: f64 = 460.0;
const CARD_MIN_DIP: f64 = 200.0;
/// Room kept for the counter, so the row does not shift while it changes.
const COUNTER_DIP: f64 = 84.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Field(SearchField),
    /// The clear button inside the Find field.
    Clear,
    Regex,
    Case,
    Word,
    Selection,
    Previous,
    Next,
    Close,
    /// The chevron that shows the replacement field.
    ToggleReplace,
    ReplaceNext,
    ReplaceAll,
    FolderDetails,
    /// A row of the grouped folder results.
    Result(ResultRow),
    /// A row of the replacement preview's page.
    Preview(usize),
    PagePrevious,
    PageNext,
    /// The top edge of the docked panel.
    Resize,
}

impl Target {
    /// What the control is called for assistive technology and in its tooltip.
    pub fn name(self) -> &'static str {
        match self {
            Self::Field(field) => label(field),
            Self::Clear => "Clear",
            Self::Regex => "Regular expression (Alt+R)",
            Self::Case => "Match case (Alt+C)",
            Self::Word => "Whole word (Alt+W)",
            Self::Selection => "Find in selection (Alt+S)",
            Self::Previous => "Previous match",
            Self::Next => "Next match",
            Self::Close => "Close",
            Self::ToggleReplace => "Show replace",
            Self::ReplaceNext => "Replace",
            Self::ReplaceAll => "Replace all",
            Self::FolderDetails => "Show single matches",
            Self::Result(_) | Self::Preview(_) => "Result",
            Self::PagePrevious => "Previous page",
            Self::PageNext => "Next page",
            Self::Resize => "Resize",
        }
    }
    /// The panel input a click on this control means.
    pub fn input(self) -> Option<SearchInput<'static>> {
        Some(match self {
            Self::Field(field) => SearchInput::Focus(field),
            Self::Regex => SearchInput::ToggleRegex,
            Self::Case => SearchInput::ToggleCase,
            Self::Word => SearchInput::ToggleWord,
            Self::Selection => SearchInput::ToggleSelection,
            Self::Previous => SearchInput::Previous,
            Self::Next => SearchInput::Next,
            Self::Close => SearchInput::Cancel,
            Self::ToggleReplace => SearchInput::ToggleReplace,
            Self::ReplaceNext => SearchInput::ReplaceNext,
            Self::ReplaceAll => SearchInput::ReplaceAll,
            Self::FolderDetails => SearchInput::FolderDetails,
            Self::Result(row) => SearchInput::Result(row),
            Self::Preview(row) => SearchInput::SelectRow(row),
            Self::PagePrevious => SearchInput::PagePrevious,
            Self::PageNext => SearchInput::PageNext,
            Self::Clear | Self::Resize => return None,
        })
    }
    fn tooltip(self) -> bool {
        matches!(
            self,
            Self::Regex
                | Self::Case
                | Self::Word
                | Self::Selection
                | Self::Previous
                | Self::Next
                | Self::Close
                | Self::ToggleReplace
                | Self::PagePrevious
                | Self::PageNext
        )
    }
}

/// What a click asks the host to do.
pub(super) enum Click {
    Input(SearchInput<'static>),
    /// Empty the Find query: the host sends `CLEAR_QUERY` in order, through
    /// its own `search_input`, so results update and the panel stays open.
    Clear,
    /// Start dragging the top edge of the docked panel.
    Resize,
    Outside,
    Inside,
}

/// The panel's own inputs that empty the Find query (focus it, select all,
/// delete). Nothing is accepted, replaced or closed.
pub(super) const CLEAR_QUERY: [SearchInput<'static>; 3] =
    [SearchInput::Focus(SearchField::Query), SearchInput::SelectAll, SearchInput::Backspace];

#[derive(Default)]
pub(super) struct View {
    pub area: Option<Rect>,
    pub(super) hits: Hits<Target>,
    pub hover: Option<Target>,
    /// True when the user clicked outside the panel so it shows unfocused styling.
    pub unfocused: bool,
    /// Panel epoch the geometry was painted for.
    pub(super) epoch: u64,
    /// Result the rows were painted for, and whether it was still changing.
    pub(super) fence: (Option<SearchKey>, bool),
    pub(super) dock: search_dock::State,
}

pub(super) fn fence(panel: &SearchPanel, session: Option<&SearchSession>) -> (Option<SearchKey>, bool) {
    let tree = session.and_then(|session| panel.tree(session));
    match tree {
        // Rows of a grouped list keep their identity while results stream in,
        // until the complete list is put into its final order.
        Some(tree) => (tree.key(), tree.is_sorted()),
        None => (session.and_then(SearchSession::key), panel.is_pending()),
    }
}

impl View {
    pub(super) fn is_text_field(&self, pointer: (usize, usize)) -> bool {
        matches!(hover(self, pointer), Some(Target::Field(_)))
    }
    pub(super) fn is_interactive(&self, pointer: (usize, usize)) -> bool {
        hover(self, pointer).is_some()
    }
    /// Painted icon buttons as toolbar entries, for the native tooltips.
    pub(super) fn tooltips(&self) -> impl Iterator<Item = menu::Tool> + '_ {
        self.hits.iter().filter(|(_, target)| self.area.is_some() && target.tooltip()).map(|(rect, target)| {
            menu::Tool {
                rect: *rect,
                icon: icons::Icon::Search,
                command: target.name(),
                enabled: true,
                selected: false,
                label: None,
            }
        })
    }
    #[cfg(all(test, windows))]
    pub(super) fn painted(&self, target: Target) -> Option<Rect> {
        self.hits.iter().find_map(|(rect, painted)| (*painted == target).then_some(*rect))
    }
    /// Record the result rows without drawing them, one pixel high each.
    #[cfg(test)]
    pub(super) fn paint_test_rows(&mut self, panel: &SearchPanel, session: Option<&SearchSession>, area: Rect) {
        self.hits = Hits::default();
        self.area = Some(area);
        self.epoch = panel.epoch();
        self.fence = fence(panel, session);
        let targets: Vec<_> = match session.and_then(|session| panel.tree(session)) {
            Some(tree) => tree.rows(0, area.h).into_iter().map(Target::Result).collect(),
            None => (0..panel.results().len()).map(Target::Preview).collect(),
        };
        for (row, target) in targets.into_iter().enumerate() {
            self.hits.push(Rect { y: area.y + row, h: 1, ..area }, target);
        }
    }
}

pub(super) fn label(field: SearchField) -> &'static str {
    match field {
        SearchField::Query => "Find",
        SearchField::Replacement => "Replace",
        SearchField::Root => "Folder",
        SearchField::Include => "Include",
        SearchField::Exclude => "Exclude",
    }
}

/// Height of fields and buttons in the search surfaces: denser than a dialog.
pub(super) fn control(s: &Sizes) -> usize {
    s.text + s.sm
}

/// One line of controls, filled from both ends.
pub(super) struct Line {
    pub left: usize,
    pub right: usize,
    pub y: usize,
    pub h: usize,
    gap: usize,
}

impl Line {
    pub fn new(area: Rect, y: usize, h: usize, gap: usize) -> Self {
        Self { left: area.x, right: area.x + area.w, y, h, gap }
    }
    pub fn rest(&self) -> usize {
        self.right.saturating_sub(self.left)
    }
    pub fn take_left(&mut self, w: usize) -> Rect {
        let rect = Rect { x: self.left, y: self.y, w: w.min(self.rest()), h: self.h };
        self.left = (rect.x + rect.w + self.gap).min(self.right);
        rect
    }
    pub fn take_right(&mut self, w: usize) -> Rect {
        let w = w.min(self.rest());
        let rect = Rect { x: self.right - w, y: self.y, w, h: self.h };
        self.right = rect.x.saturating_sub(self.gap).max(self.left);
        rect
    }
}

/// Everything a control needs to paint itself and to record where it is.
pub(super) struct Painter<'a> {
    pub pixels: &'a mut [u32],
    pub stride: usize,
    pub font: &'a mut font::UiFont,
    pub c: Colors,
    pub s: Sizes,
    pub hover: Option<Target>,
    pub hits: Hits<Target>,
}

impl Painter<'_> {
    pub fn text(&mut self, rect: Rect, text: &str, color: u32) -> usize {
        desktop::label(self.pixels, self.stride, self.font, rect, text, color)
    }
    pub fn field(&mut self, panel: &SearchPanel, field: SearchField, rect: Rect, placeholder: &str, focused: bool) {
        let (text, cursor) = panel.text(field);
        let clear = field == SearchField::Query && !text.is_empty();
        let hovered = self.hover == Some(Target::Field(field));
        let field_text = Field { text, cursor, placeholder, focused, hovered, search: false, clear };
        desktop::text_field_with_clear_hover(
            self.pixels,
            self.stride,
            self.font,
            rect,
            field_text,
            clear && self.hover == Some(Target::Clear),
            &self.c,
            &self.s,
        );
        self.hits.push(rect, Target::Field(field));
        if clear {
            self.hits.push(desktop::field_clear(rect, &self.s), Target::Clear);
        }
    }
    pub fn icon(&mut self, rect: Rect, icon: Icon, target: Target, enabled: bool) {
        let hovered = self.hover == Some(target);
        desktop::icon_button(self.pixels, self.stride, rect, icon, hovered, enabled, &self.c, &self.s);
        if enabled {
            self.hits.push(rect, target);
        }
    }
    /// An option that is on or off: plain at rest, filled and framed when on.
    fn toggle_frame(&mut self, rect: Rect, on: bool, target: Target) -> u32 {
        if on {
            Canvas::new(self.pixels, self.stride).round_rect(rect, self.s.radius, self.c.accent);
            let fill = inset(rect, self.s.hairline);
            Canvas::new(self.pixels, self.stride).round_rect(fill, self.s.fill_radius(self.s.radius), self.c.selected);
        } else if self.hover == Some(target) {
            Canvas::new(self.pixels, self.stride).round_rect(rect, self.s.radius, self.c.hover);
        }
        self.hits.push(rect, target);
        if on { self.c.fg } else { self.c.muted }
    }
    pub fn toggle(&mut self, rect: Rect, text: &str, on: bool, target: Target) {
        let color = self.toggle_frame(rect, on, target);
        let width = self.font.measure(text, rect.w);
        let baseline = self.font.baseline(rect.y, rect.h);
        self.font.draw(self.pixels, self.stride, rect, rect.x + (rect.w - width) / 2, baseline, text, color);
    }
    pub fn toggle_icon(&mut self, rect: Rect, icon: icons::Icon, on: bool, target: Target) {
        let color = self.toggle_frame(rect, on, target);
        let center = (rect.x as f32 + rect.w as f32 / 2.0, rect.y as f32 + rect.h as f32 / 2.0);
        icons::draw(self.pixels, self.stride, icon, center, self.s.icon * 3 / 2, color);
    }
    pub fn button(&mut self, rect: Rect, text: &str, target: Target, enabled: bool) {
        let (pixels, stride) = (&mut *self.pixels, self.stride);
        if enabled {
            let hovered = self.hover == Some(target);
            desktop::button(pixels, stride, self.font, rect, text, Style::Secondary, hovered, false, &self.c, &self.s);
            self.hits.push(rect, target);
            return;
        }
        let border = chrome::mix(self.c.surface, self.c.border, 0x80);
        Canvas::new(pixels, stride).round_rect(rect, self.s.radius, border);
        Canvas::new(pixels, stride).round_rect(inset(rect, self.s.hairline), self.s.radius, self.c.surface);
        let clip = desktop::button_clip(rect, self.s.inner);
        let fitted = self.font.fit(text, clip.w);
        let width = self.font.measure(&fitted, clip.w);
        let baseline = self.font.baseline(rect.y, rect.h);
        self.font.draw(pixels, stride, clip, clip.x + (clip.w - width) / 2, baseline, &fitted, self.c.disabled);
    }
    /// The chevron in front of the first field.
    pub fn chevron(&mut self, rect: Rect, open: bool) {
        self.icon(rect, if open { Icon::Down } else { Icon::Forward }, Target::ToggleReplace, true);
    }
    /// Case, whole word and regular expression, in the order of the mockup.
    pub fn options(&mut self, line: &mut Line, panel: &SearchPanel) {
        let options = panel.options();
        for (text, on, target) in [
            ("Aa", options.case_sensitive, Target::Case),
            ("W", options.whole_word, Target::Word),
            (".*", options.regex, Target::Regex),
        ] {
            let rect = line.take_left(line.h);
            self.toggle(rect, text, on, target);
        }
    }
}

struct Card {
    rect: Rect,
    one_line: bool,
}

fn card(panel: &SearchPanel, m: &Metrics, body: TabArea) -> Option<Card> {
    let s = Sizes::new(m);
    let w = body.width.saturating_sub(m.bar + 2 * s.gap).min(m.dip(CARD_DIP));
    let one_line = w >= m.dip(ONE_LINE_DIP);
    let lines = 1 + usize::from(!one_line) + usize::from(panel.mode() == SearchMode::Replace);
    let message = if panel.message().is_some() { s.text + s.xs } else { 0 };
    let h = 2 * s.sm + lines * control(&s) + (lines - 1) * s.xs + message;
    let rect = Rect { x: (body.x + body.width).saturating_sub(m.bar + s.gap + w), y: body.y + s.gap, w, h };
    (w >= m.dip(CARD_MIN_DIP) && s.gap + h <= body.height).then_some(Card { rect, one_line })
}

/// Card rectangle: top right of the text, clear of the scrollbar.
pub(super) fn area(panel: &SearchPanel, m: &Metrics, body: TabArea) -> Option<Rect> {
    card(panel, m, body).map(|card| card.rect)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    panel: &SearchPanel,
    counter: &str,
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    theme: &Theme,
    m: &Metrics,
    body: TabArea,
    view: &mut View,
) -> Option<Rect> {
    view.hits = Hits::default();
    view.area = None;
    let Card { rect, one_line } = card(panel, m, body)?;
    let (c, s) = (Colors::new(theme), Sizes::new(m));
    desktop::card(pixels, stride, rect, &c, &s);
    let mut p = Painter { pixels, stride, font, c, s, hover: view.hover, hits: Hits::default() };
    let inner = inset(rect, s.sm);
    let square = control(&s);
    let focused = |field| !view.unfocused && panel.field() == field;
    let mut line = Line::new(inner, inner.y, square, s.xs);
    let chevron = line.take_left(square);
    let field_x = line.left;
    p.chevron(chevron, panel.mode() == SearchMode::Replace);
    for (icon, target) in [(Icon::Close, Target::Close), (Icon::Down, Target::Next), (Icon::Up, Target::Previous)] {
        let rect = line.take_right(square);
        p.icon(rect, icon, target, true);
    }
    let width = p.font.measure(counter, m.dip(CARD_DIP)).max(m.dip(COUNTER_DIP));
    if one_line {
        let clip = line.take_right(width);
        desktop::label_right(p.pixels, stride, p.font, clip, counter, c.muted);
        let options = 4 * (square + s.xs);
        let field = line.take_left(line.rest().saturating_sub(options));
        p.field(panel, SearchField::Query, field, "Find", focused(SearchField::Query));
    } else {
        let field = line.take_left(line.rest());
        p.field(panel, SearchField::Query, field, "Find", focused(SearchField::Query));
        line = Line::new(
            Rect { x: field_x, w: inner.x + inner.w - field_x, ..inner },
            line.y + square + s.xs,
            square,
            s.xs,
        );
        let clip = line.take_right(width);
        desktop::label_right(p.pixels, stride, p.font, clip, counter, c.muted);
    }
    p.options(&mut line, panel);
    let selection = line.take_left(square);
    p.toggle_icon(selection, icons::Icon::SelectAll, panel.options().in_selection, Target::Selection);
    let mut y = line.y + square + s.xs;
    if panel.mode() == SearchMode::Replace {
        let mut line = Line::new(Rect { x: field_x, w: inner.x + inner.w - field_x, ..inner }, y, square, s.xs);
        for (text, target) in [("Replace all", Target::ReplaceAll), ("Replace", Target::ReplaceNext)] {
            let rect = line.take_right(desktop::button_width(p.font, text, &s));
            p.button(rect, text, target, panel.can_replace());
        }
        let field = line.take_left(line.rest());
        p.field(panel, SearchField::Replacement, field, "Replace", focused(SearchField::Replacement));
        y += square + s.xs;
    }
    if let Some((message, error)) = panel.message() {
        let clip = Rect { x: field_x, y, w: inner.x + inner.w - field_x, h: s.text };
        desktop::label(p.pixels, stride, p.font.small(), clip, message, if error { c.error } else { c.muted });
    }
    view.hits = p.hits;
    view.area = Some(rect);
    view.epoch = panel.epoch();
    Some(rect)
}

/// Click against the painted geometry. A repaint for another panel epoch or
/// a different rectangle makes older geometry inert.
pub(super) fn click(
    view: &View,
    panel: &SearchPanel,
    session: Option<&SearchSession>,
    current: Option<Rect>,
    pointer: (usize, usize),
) -> Click {
    let Some(area) = view.area else { return Click::Inside };
    if current != Some(area) || view.epoch != panel.epoch() {
        return Click::Inside;
    }
    if !area.contains(pointer) {
        return Click::Outside;
    }
    let Some(target) = view.hits.at(pointer) else { return Click::Inside };
    let stale = match target {
        Target::Result(_) | Target::Preview(_) | Target::PagePrevious | Target::PageNext => {
            view.fence != fence(panel, session)
        }
        Target::ReplaceNext | Target::ReplaceAll => !panel.can_replace(),
        _ => false,
    };
    match target {
        _ if stale => Click::Inside,
        Target::Clear => Click::Clear,
        Target::Resize => Click::Resize,
        target => target.input().map_or(Click::Inside, Click::Input),
    }
}

pub(super) fn hover(view: &View, pointer: (usize, usize)) -> Option<Target> {
    view.area.filter(|area| area.contains(pointer)).and_then(|_| view.hits.at(pointer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    fn body(w: f64, h: f64, m: &Metrics) -> TabArea {
        TabArea { x: 0, y: m.menu + m.tabs, width: m.dip(w), height: m.dip(h) - m.menu - m.tabs - m.status }
    }

    #[test]
    fn card_stays_small_inside_the_text_and_grows_only_for_replace() {
        let mut panels = [SearchMode::Find, SearchMode::Replace].map(|mode| {
            let mut panel = SearchPanel::default();
            panel.open(mode, &Default::default()).unwrap();
            panel
        });
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let m = Metrics::new(scale);
            for (w, h) in [(1440.0, 900.0), (800.0, 600.0), (440.0, 420.0), (360.0, 300.0)] {
                let body = body(w, h, &m);
                let [find, replace] = [0, 1].map(|index| area(&panels[index], &m, body).expect("the card fits"));
                assert!(find.x >= body.x && find.x + find.w + m.bar <= body.x + body.width);
                assert!(replace.y >= body.y && replace.y + replace.h <= body.y + body.height);
                let lines = if w >= 800.0 { 1.0 } else { 2.0 };
                assert!(find.h <= m.dip(44.0 * lines), "{w}: {find:?}");
                assert!(replace.h > find.h && replace.y == find.y, "replace adds a row below");
            }
            assert!(area(&panels[0], &m, body(150.0, 300.0, &m)).is_none());
        }
        // Something to say takes one more line instead of covering the controls.
        let m = Metrics::new(1.0);
        let quiet = area(&panels[0], &m, body(800.0, 600.0, &m)).unwrap();
        panels[0].set_error("Unclosed group".into());
        assert!(area(&panels[0], &m, body(800.0, 600.0, &m)).unwrap().h > quiet.h);
    }

    #[test]
    fn replacement_buttons_follow_query_readiness_and_emit_typed_inputs() {
        let mut workspace = Workspace::new(kwil_view_model::View::new(None)).unwrap();
        workspace
            .execute("edit.insert", &CommandArgs { text: Some("one one".into()), ..Default::default() }, 1)
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let mut session = SearchSession::new(move || {
            let _ = tx.send(());
        })
        .unwrap();
        let mut panel = SearchPanel::default();
        panel.command(&mut session, &workspace, "search.replace", &Default::default()).unwrap();
        let area = Rect { x: 0, y: 0, w: 100, h: 40 };
        let one = Rect { x: 0, y: 0, w: 50, h: 40 };
        let mut view = View { area: Some(area), epoch: panel.epoch(), ..Default::default() };
        view.hits.push(one, Target::ReplaceNext);
        view.hits.push(Rect { x: 50, ..one }, Target::ReplaceAll);
        let at = |view: &View, panel: &SearchPanel, session: &SearchSession, x| {
            click(view, panel, Some(session), Some(area), (x, 10))
        };
        assert!(matches!(at(&view, &panel, &session, 10), Click::Inside));
        panel.input(&mut session, &workspace, SearchInput::Text("one")).unwrap();
        view.epoch = panel.epoch();
        assert!(matches!(at(&view, &panel, &session, 60), Click::Inside), "pending matches are disabled");
        let deadline = Instant::now() + Duration::from_secs(5);
        while panel.is_pending() {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("bounded search readiness");
            panel.worker_ready(&mut session, &workspace);
        }
        assert!(matches!(at(&view, &panel, &session, 10), Click::Input(SearchInput::ReplaceNext)));
        assert!(matches!(at(&view, &panel, &session, 60), Click::Input(SearchInput::ReplaceAll)));
        panel.input(&mut session, &workspace, SearchInput::Focus(SearchField::Replacement)).unwrap();
        assert!(matches!(at(&view, &panel, &session, 10), Click::Inside), "old input epoch geometry is inert");
        panel.take_shutdown(&mut session).unwrap_or_else(|_| panic!("shutdown ownership")).shutdown().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn every_card_control_is_painted_named_and_separate_in_wide_and_narrow_windows() {
        let m = Metrics::new(1.5);
        let mut font = font::UiFont::load(m.text_px()).expect("Windows chrome face");
        let mut panel = SearchPanel::default();
        panel.open(SearchMode::Replace, &Default::default()).unwrap();
        panel.deferred_input(SearchInput::Text("needle")).unwrap();
        for width in [1200.0, 420.0] {
            let body = body(width, 700.0, &m);
            let mut view = View::default();
            let mut pixels = vec![0u32; body.width * (body.y + body.height)];
            let theme = theme_ui::chrome();
            let counter = "12,345 of 678,901";
            draw(&panel, counter, &mut pixels, body.width, &mut font, &theme, &m, body, &mut view).expect("fits");
            let area = view.area.unwrap();
            let controls: Vec<_> = view.hits.iter().filter(|(_, target)| *target != Target::Clear).collect();
            for expected in [
                Target::ToggleReplace,
                Target::Field(SearchField::Query),
                Target::Case,
                Target::Word,
                Target::Regex,
                Target::Selection,
                Target::Previous,
                Target::Next,
                Target::Close,
                Target::Field(SearchField::Replacement),
            ] {
                assert!(controls.iter().any(|(_, target)| *target == expected), "{expected:?} at {width}");
                assert!(!expected.name().is_empty());
            }
            for (index, (a, _)) in controls.iter().enumerate() {
                assert!(a.x >= area.x && a.x + a.w <= area.x + area.w && a.y + a.h <= area.y + area.h);
                assert!(a.w >= m.dip(20.0), "nothing is squeezed away at {width}: {a:?}");
                for (b, _) in &controls[index + 1..] {
                    let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                    assert!(apart, "{a:?} overlaps {b:?} at {width}");
                }
            }
            let names: Vec<_> = view.tooltips().map(|tool| tool.command).collect();
            for name in ["Match case (Alt+C)", "Whole word (Alt+W)", "Regular expression (Alt+R)"] {
                assert!(names.contains(&name), "{name} has a tooltip");
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn find_clear_button_empties_the_query_through_the_panel_and_keeps_it_open() {
        // R5: the X used to sit on the field's own target, so it only focused the field.
        let m = Metrics::new(1.0);
        let mut font = font::UiFont::load(m.text_px()).expect("Windows chrome face");
        let mut panel = SearchPanel::default();
        panel.open(SearchMode::Find, &Default::default()).unwrap();
        panel.deferred_input(SearchInput::Text("needle")).unwrap();
        let body = body(1000.0, 600.0, &m);
        let mut view = View::default();
        let mut pixels = vec![0u32; 1000 * 600];
        let theme = theme_ui::chrome();
        let area = draw(&panel, "", &mut pixels, 1000, &mut font, &theme, &m, body, &mut view).expect("fits");
        let x = view.painted(Target::Clear).expect("X is clickable");
        let field = view.painted(Target::Field(SearchField::Query)).expect("query field");
        let center = (x.x + x.w / 2, x.y + x.h / 2);
        assert!(matches!(click(&view, &panel, None, Some(area), center), Click::Clear));
        assert!(matches!(
            click(&view, &panel, None, Some(area), (field.x + 4, field.y + field.h / 2)),
            Click::Input(SearchInput::Focus(SearchField::Query))
        ));
        for input in CLEAR_QUERY {
            panel.deferred_input(input).unwrap();
        }
        assert_eq!(panel.text(SearchField::Query).0, "", "the query is empty");
        assert!(panel.is_open(), "clearing keeps the card open");
        // An empty query offers no X.
        draw(&panel, "", &mut pixels, 1000, &mut font, &theme, &m, body, &mut view).unwrap();
        assert!(view.painted(Target::Clear).is_none());
    }
}
