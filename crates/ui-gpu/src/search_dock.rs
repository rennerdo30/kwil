//! Find in Files and Replace in Files, docked below the text. The panel takes
//! its height from the window body, so the text above stays visible, scrolls by
//! copy and can be edited. Rows of the result list are laid out only while
//! they are visible.
use super::*;
use crate::canvas::Canvas;
use chrome::Metrics;
use desktop::{Colors, Hits, Icon, RowLook, RowState, Sizes};
use kwil_core_commands::theme::{Theme, UiRole};
use kwil_view_model::TabArea;
use kwil_view_model::search_panel::{SearchField, SearchMode, SearchPanel};
use kwil_view_model::search_results::{ResultLine, ResultRow, ResultTree};
use kwil_view_model::search_session::SearchSession;
use search_view::{Line, Painter, Target, View, control, label};

/// Result rows of a panel nobody has resized yet.
const DEFAULT_ROWS: usize = 8;
/// Rows a panel keeps in a small window or when dragged, if there is room.
const MIN_ROWS: usize = 3;
/// Text lines that always stay visible above the panel.
const TEXT_ROWS: usize = 3;
/// Below this width the folder gets a line of its own.
const ONE_LINE_DIP: f64 = 620.0;
const FIELD_DIP: f64 = 420.0;
const FILTER_DIP: f64 = 220.0;
const NUMBER_DIGITS: usize = 3;
/// Results one page of the replacement preview holds.
const PREVIEW_PAGE: u64 = 32;

/// Time between two repaints while results stream in; the end of a search
/// always paints at once.
const PACE: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Pace {
    last: Option<std::time::Instant>,
    /// When results that were not painted yet are due.
    pub due: Option<std::time::Instant>,
}
impl Pace {
    /// True when the news of this wake may be painted now.
    pub fn admit(&mut self, streaming: bool, now: std::time::Instant) -> bool {
        if !streaming {
            *self = Self::default();
            return true;
        }
        match self.last {
            Some(last) if now < last + PACE => {
                self.due.get_or_insert(last + PACE);
                false
            }
            _ => {
                *self = Self { last: Some(now), due: None };
                true
            }
        }
    }
    pub fn take_due(&mut self, now: std::time::Instant) -> bool {
        let due = self.due.is_some_and(|due| due <= now);
        if due {
            *self = Self { last: Some(now), due: None };
        }
        due
    }
}

/// Host state of the docked panel; its height is remembered with the window.
#[derive(Default)]
pub(super) struct State {
    pub pace: Pace,
    /// Height in DIPs the user dragged the panel to.
    pub height: Option<f64>,
    /// Distance of the pointer from the panel's top edge while dragging.
    pub drag: Option<usize>,
    /// Rectangle of the last frame; another one repaints the whole window.
    pub painted: Option<Rect>,
    /// First visible row of the result list.
    pub scroll: usize,
    /// Selection the list was last scrolled to.
    revealed: Option<ResultRow>,
    pub visible: usize,
}

fn row_height(s: &Sizes) -> usize {
    s.text + s.xs
}
fn head_height(lines: usize, s: &Sizes) -> usize {
    s.sm + lines * (control(s) + s.sm)
}
/// Height of a panel with this many field lines and result rows.
fn panel_height(lines: usize, rows: usize, s: &Sizes) -> usize {
    head_height(lines, s) + rows * row_height(s) + s.xs
}

/// Field lines in display order for a panel this wide.
fn all_lines(panel: &SearchPanel, width: usize, m: &Metrics) -> Vec<&'static [SearchField]> {
    use SearchField::*;
    let mut lines: Vec<&'static [SearchField]> = vec![&[Query]];
    if panel.visible_fields().contains(&Replacement) {
        lines.push(&[Replacement]);
    }
    if width >= m.dip(ONE_LINE_DIP) {
        lines.push(&[Root, Include, Exclude]);
    } else {
        lines.extend([&[Root][..], &[Include, Exclude]]);
    }
    lines
}
/// The lines that fit above at least one result row. The focused field always
/// stays, so Tab reaches every field even in a very small window.
fn lines(panel: &SearchPanel, area: Rect, m: &Metrics) -> Vec<&'static [SearchField]> {
    let s = Sizes::new(m);
    let mut lines = all_lines(panel, area.w, m);
    while lines.len() > 1 && panel_height(lines.len(), 1, &s) > area.h {
        let spare = |line: &[SearchField]| !line.contains(&panel.field());
        let first_may_go = lines.len() == 2;
        let Some(at) = lines.iter().enumerate().rposition(|(index, line)| spare(line) && (index > 0 || first_may_go))
        else {
            break;
        };
        lines.remove(at);
    }
    lines
}

/// The part of the window body the panel takes, or None when it is closed or
/// the body has no room for it. `line` is the height of a text line, which
/// grows with the editor font and zoom.
pub(super) fn area(panel: &SearchPanel, body: TabArea, m: &Metrics, line: usize, dragged: Option<f64>) -> Option<Rect> {
    if !panel.is_open() || panel.mode() != SearchMode::Files {
        return None;
    }
    let s = Sizes::new(m);
    let lines = all_lines(panel, body.width, m).len();
    let least = panel_height(1, 1, &s);
    if body.height < least || body.width == 0 {
        return None;
    }
    let most = body.height.saturating_sub(m.bar + TEXT_ROWS * line.max(s.text)).max(least);
    let wanted = dragged.map_or(panel_height(lines, DEFAULT_ROWS, &s).min(body.height / 2), |dip| m.dip(dip));
    let height = wanted.max(panel_height(lines, MIN_ROWS, &s)).min(most);
    Some(Rect { x: body.x, y: body.y + body.height - height, w: body.width, h: height })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    panel: &SearchPanel,
    session: Option<&SearchSession>,
    pixels: &mut [u32],
    stride: usize,
    font: &mut font::UiFont,
    theme: &Theme,
    m: &Metrics,
    area: Rect,
    view: &mut View,
) {
    let (c, s) = (Colors::new(theme), Sizes::new(m));
    // Controls sit on the panel colour here, not on a lifted card.
    let c = Colors { surface: c.sidebar, ..c };
    Canvas::new(pixels, stride).fill(area, c.surface);
    let edge = Rect { h: s.hairline, ..area };
    let grip = view.dock.drag.is_some() || view.hover == Some(Target::Resize);
    let (edge, color) = if grip { (Rect { h: s.focus, ..edge }, c.accent) } else { (edge, c.border) };
    Canvas::new(pixels, stride).fill(edge, color);
    let mut p = Painter { pixels, stride, font, c, s, hover: view.hover, hits: Hits::default() };
    p.hits.push(Rect { h: s.sm, ..area }, Target::Resize);
    let inner = Rect { x: area.x + s.sm, w: area.w.saturating_sub(s.sm + s.md), ..area };
    let fields = lines(panel, area, m);
    draw_fields(&mut p, panel, session, inner, &fields, m, view.unfocused);
    let top = area.y + head_height(fields.len(), &s);
    let list = Rect { y: top, h: (area.y + area.h).saturating_sub(top + s.xs), ..inner };
    let row = row_height(&s);
    view.dock.visible = (list.h / row).max(1);
    let list = Rect { h: view.dock.visible * row, ..list };
    match session.and_then(|session| panel.tree(session)) {
        Some(tree) if !tree.is_empty() => draw_tree(&mut p, panel, tree, theme, list, &mut view.dock),
        _ if !panel.results().is_empty() => draw_preview(&mut p, panel, list),
        _ => {}
    }
    view.hits = p.hits;
    view.area = Some(area);
    view.epoch = panel.epoch();
    view.fence = search_view::fence(panel, session);
}

fn draw_fields(
    p: &mut Painter<'_>,
    panel: &SearchPanel,
    session: Option<&SearchSession>,
    inner: Rect,
    lines: &[&[SearchField]],
    m: &Metrics,
    unfocused: bool,
) {
    let (c, s) = (p.c, p.s);
    let square = control(&s);
    let focused = |field| !unfocused && !panel.list_focused() && panel.field() == field;
    // The first labels share one column, so the fields below each other align.
    let column = lines.iter().map(|line| p.font.measure(label(line[0]), inner.w)).max().unwrap_or(0);
    let mut query_width = m.dip(FIELD_DIP);
    let mut y = inner.y + s.sm;
    for (index, fields) in lines.iter().enumerate() {
        let mut line = Line::new(inner, y, square, s.xs);
        y += square + s.sm;
        let lead = line.take_left(square);
        if index == 0 {
            p.chevron(lead, panel.visible_fields().contains(&SearchField::Replacement));
            let close = line.take_right(square);
            p.icon(close, Icon::Close, Target::Close, true);
        }
        let name = line.take_left(column + s.xs);
        p.text(name, label(fields[0]), c.muted);
        match fields[0] {
            SearchField::Query => {
                let status = panel.status();
                let wanted = p.font.measure(status, line.rest() / 2);
                let options = 3 * (square + s.xs);
                query_width = query_width.min(line.rest().saturating_sub(options + wanted + s.md));
                let field = line.take_left(query_width);
                p.field(panel, SearchField::Query, field, "", focused(SearchField::Query));
                p.options(&mut line, panel);
                line.left = (line.left + s.sm).min(line.right);
                let clip = line.take_left(line.rest());
                let error = matches!(panel.message(), Some((_, true)));
                desktop::label_right(p.pixels, p.stride, p.font, clip, status, if error { c.error } else { c.muted });
            }
            SearchField::Replacement => draw_replace(p, panel, session, line, query_width, focused(fields[0])),
            _ => draw_filters(p, panel, line, fields, m, focused),
        }
    }
}

/// Replacement text, then what to do with it: preview first, apply after.
fn draw_replace(
    p: &mut Painter<'_>,
    panel: &SearchPanel,
    session: Option<&SearchSession>,
    mut line: Line,
    query_width: usize,
    focused: bool,
) {
    let s = p.s;
    let preview = panel.folder_preview();
    let ready = panel.can_replace();
    let mut buttons = vec![("Preview", Target::ReplaceNext, ready), ("Apply", Target::ReplaceAll, ready && preview)];
    if preview {
        let text = if panel.folder_match_preview() { "Back to files" } else { "Single matches" };
        buttons.push((text, Target::FolderDetails, !panel.is_pending()));
    }
    let widths: Vec<_> = buttons.iter().map(|(text, ..)| desktop::button_width(p.font, text, &s)).collect();
    let room = line.rest().saturating_sub(widths.iter().map(|width| width + s.xs).sum());
    let field = line.take_left(query_width.min(room));
    p.field(panel, SearchField::Replacement, field, "", focused);
    for ((text, target, enabled), width) in buttons.into_iter().zip(widths) {
        let rect = line.take_left(width);
        p.button(rect, text, target, enabled);
    }
    let Some(state) = session.map(SearchSession::state).filter(|state| preview && state.files_seen > PREVIEW_PAGE)
    else {
        return;
    };
    let more = state.file_first + PREVIEW_PAGE < state.files_seen;
    for (icon, target, enabled) in
        [(Icon::Down, Target::PageNext, more), (Icon::Up, Target::PagePrevious, state.file_first > 0)]
    {
        let rect = line.take_right(line.h);
        p.icon(rect, icon, target, enabled && !panel.is_pending());
    }
}

fn draw_filters(
    p: &mut Painter<'_>,
    panel: &SearchPanel,
    mut line: Line,
    fields: &[SearchField],
    m: &Metrics,
    focused: impl Fn(SearchField) -> bool,
) {
    let (c, s) = (p.c, p.s);
    let names: Vec<_> = fields[1..].iter().map(|field| p.font.measure(label(*field), line.h * 4) + s.xs).collect();
    let taken: usize = names.iter().map(|name| name + s.sm + 2 * s.xs).sum();
    let rest = line.rest().saturating_sub(taken);
    // The folder path is the longest text of the three.
    let folder = fields[0] == SearchField::Root;
    let shares = fields.len() + usize::from(folder);
    let most = |field| if field == SearchField::Root { m.dip(FIELD_DIP) } else { m.dip(FILTER_DIP) };
    for (index, &field) in fields.iter().enumerate() {
        if index > 0 {
            line.left = (line.left + s.sm).min(line.right);
            let name = line.take_left(names[index - 1]);
            p.text(name, label(field), c.muted);
        }
        let share = rest / shares * if field == SearchField::Root { 2 } else { 1 };
        let rect = line.take_left(share.min(most(field)));
        // Examples show the pattern syntax while the field is empty.
        let example = match field {
            SearchField::Include => "e.g. *.rs",
            SearchField::Exclude => "e.g. target/**",
            _ => "",
        };
        p.field(panel, field, rect, example, focused(field));
    }
}

fn draw_tree(p: &mut Painter<'_>, panel: &SearchPanel, tree: &ResultTree, theme: &Theme, list: Rect, dock: &mut State) {
    let (c, s) = (p.c, p.s);
    let total = tree.row_count();
    let last = total.saturating_sub(dock.visible);
    if tree.selected() != dock.revealed {
        dock.revealed = tree.selected();
        if let Some(row) = tree.selected() {
            dock.scroll = desktop::reveal(dock.scroll, tree.index_of(row), dock.visible, total);
        }
    }
    dock.scroll = dock.scroll.min(last);
    let height = row_height(&s);
    let width = if total > dock.visible { list.w.saturating_sub(s.thumb + s.xs) } else { list.w };
    let rows = tree.rows(dock.scroll, dock.visible);
    let digits = rows
        .iter()
        .filter_map(|row| tree.target(*row))
        .map(|(_, _, number)| number.to_string().len())
        .max()
        .unwrap_or(0)
        .max(NUMBER_DIGITS);
    let look = RowLook::on(&c, c.surface, s.radius);
    for (index, row) in rows.into_iter().enumerate() {
        let rect = Rect { y: list.y + index * height, w: width, h: height, ..list };
        let state = RowState::new(tree.selected() == Some(row), p.hover == Some(Target::Result(row)));
        desktop::row_in(p.pixels, p.stride, rect, state, &look, &s);
        p.hits.push(rect, Target::Result(row));
        let text = Rect { x: rect.x + control(&s), w: rect.w.saturating_sub(control(&s) + s.sm), ..rect };
        match row {
            ResultRow::File(file) => {
                let file = &tree.files()[file];
                let icon = if file.collapsed { icons::Icon::Forward } else { icons::Icon::Down };
                let center = (rect.x as f32 + control(&s) as f32 / 2.0, rect.y as f32 + rect.h as f32 / 2.0);
                if !file.lines.is_empty() {
                    icons::draw(p.pixels, p.stride, icon, center, s.icon * 3 / 2, c.muted);
                }
                let path = desktop::visible(&panel.result_path(&file.path).to_string_lossy(), desktop::SCALARS);
                let path = p.font.fit_tail(&path, text.w * 3 / 4);
                let end = p.text(text, &path, c.fg);
                let note = Rect { x: end + s.sm, w: (text.x + text.w).saturating_sub(end + s.sm), ..text };
                let small = p.font.small();
                match &file.error {
                    Some(error) => desktop::label(p.pixels, p.stride, small, note, error, c.error),
                    None => {
                        let count = kwil_view_model::search_session::grouped(file.lines.len() as u64);
                        desktop::label(p.pixels, p.stride, small, note, &count, c.muted)
                    }
                };
            }
            ResultRow::Line { file, line } => {
                let ground = match state {
                    RowState { selected: true, .. } => look.selected,
                    RowState { hovered: true, .. } => look.hover,
                    _ => c.surface,
                };
                let mark = crate::canvas::blend(ground, theme_ui::rgb(theme, UiRole::SearchMatch), CURRENT_BLEND);
                draw_line(p, &tree.files()[file].lines[line], text, digits, mark);
            }
        }
    }
    desktop::scroll_thumb(p.pixels, p.stride, list, dock.scroll, dock.visible, total, &c, &s);
}

fn draw_line(p: &mut Painter<'_>, line: &ResultLine, rect: Rect, digits: usize, mark: u32) {
    let (c, s) = (p.c, p.s);
    let mono = p.font.monospace();
    let cell = mono.width("0").max(1);
    let baseline = mono.baseline(rect.y, rect.h);
    let number = format!("{:>digits$}", line.number);
    let pen = mono.draw(p.pixels, p.stride, rect, rect.x, baseline, &number, c.muted);
    let clip = Rect { x: pen + s.md, w: (rect.x + rect.w).saturating_sub(pen + s.md), ..rect };
    let mut pen = clip.x;
    for (text, matched) in line.pieces(clip.w / cell) {
        if matched {
            let width = mono.width(&text).min((clip.x + clip.w).saturating_sub(pen));
            let height = s.text.min(rect.h);
            let fill = Rect { x: pen, y: rect.y + (rect.h - height) / 2, w: width, h: height };
            Canvas::new(p.pixels, p.stride).fill(fill, mark);
        }
        pen = mono.draw(p.pixels, p.stride, clip, pen, baseline, &text, c.fg);
    }
}

/// One page of the replacement preview: files, or the matches of one file,
/// each with the checkbox that includes it.
fn draw_preview(p: &mut Painter<'_>, panel: &SearchPanel, list: Rect) {
    let (c, s) = (p.c, p.s);
    let height = row_height(&s);
    let visible = (list.h / height).max(1);
    let rows = panel.results();
    let first = desktop::reveal(0, panel.selected(), visible, rows.len());
    let width = if rows.len() > visible { list.w.saturating_sub(s.thumb + s.xs) } else { list.w };
    let look = RowLook::on(&c, c.surface, s.radius);
    for (offset, row) in rows.iter().skip(first).take(visible).enumerate() {
        let (index, rect) = (first + offset, Rect { y: list.y + offset * height, w: width, h: height, ..list });
        let hovered = p.hover == Some(Target::Preview(index));
        desktop::row_in(p.pixels, p.stride, rect, RowState::new(index == panel.selected(), hovered), &look, &s);
        let text = Rect { x: rect.x + s.sm, w: rect.w.saturating_sub(2 * s.sm), ..rect };
        match row.included {
            Some(on) => {
                p.hits.push(rect, Target::Preview(index));
                desktop::checkbox(p.pixels, p.stride, p.font, text, row.text(), on, hovered, false, true, &c, &s);
            }
            None => {
                p.hits.push(rect, Target::Preview(index));
                p.text(text, &row.label, c.error);
            }
        }
    }
    desktop::scroll_thumb(p.pixels, p.stride, list, first, visible, rows.len(), &c, &s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn streaming_results_repaint_a_few_times_per_second_and_lose_nothing() {
        let mut pace = Pace::default();
        let start = Instant::now();
        // 10,000 results arrive in 313 pages within one second.
        let wakes = (0..313).map(|n| start + Duration::from_millis(n * 1000 / 313));
        let painted = wakes.filter(|now| pace.admit(true, *now) || pace.take_due(*now)).count();
        assert!((2..=5).contains(&painted), "{painted} repaints");
        // What was held back is painted even if nothing else ever arrives.
        let due = pace.due.expect("the last pages are not on screen yet");
        assert!(due <= start + Duration::from_secs(1) + PACE);
        assert!(!pace.take_due(due - Duration::from_millis(1)) && pace.take_due(due) && pace.due.is_none());
        pace.admit(true, due);
        assert!(pace.admit(false, due), "the end of the search paints at once");
        assert!(pace.due.is_none());
    }

    #[test]
    fn three_text_lines_stay_above_the_panel_also_with_large_text() {
        let mut panel = SearchPanel::default();
        panel.open(SearchMode::Files, &Default::default()).unwrap();
        for scale in [1.0, 1.5] {
            let m = Metrics::new(scale);
            for (width, height) in [(1200.0, 700.0), (800.0, 520.0), (640.0, 400.0)] {
                let body = TabArea { x: 0, y: 0, width: m.dip(width), height: m.dip(height) };
                for line in [20.0, 30.0, 40.0].map(|dip| m.dip(dip)) {
                    for dragged in [None, Some(5000.0)] {
                        let area = area(&panel, body, &m, line, dragged).expect("room for the panel");
                        let text = body.height - area.h - m.bar;
                        assert!(text / line >= TEXT_ROWS, "{width}x{height}: {} lines of {line}px", text / line);
                    }
                }
            }
        }
    }
}
