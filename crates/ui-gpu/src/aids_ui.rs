//! Drawing of the shared editing aids for both row painters: the gutter with
//! its change marks, indent guides and changes in the signal strip.
use super::*;
use crate::canvas::Canvas;
use kwil_core_commands::theme::{Theme, UiRole};
use kwil_view_model::editing_aids::{AidOptions, RowAids};
use std::ops::Range;

/// What a row painter needs besides its own text model.
#[derive(Clone, Copy)]
pub(super) struct Aid<'a> {
    pub row: Option<&'a RowAids>,
    pub tab: usize,
    pub metrics: &'a chrome::Metrics,
}

/// Gutter surface, hairline and change marks. Rows past the end of the text
/// use it too, so the gutter runs down to the end of the text area.
pub(super) fn gutter(canvas: &mut Canvas, theme: &Theme, area: Rect, aid: Aid<'_>) {
    if area.w == 0 || area.h == 0 {
        return;
    }
    let surface = theme_ui::rgb(theme, UiRole::GutterBackground);
    let border = theme_ui::rgb(theme, UiRole::Border);
    canvas.fill(area, surface);
    canvas.fill(Rect { x: area.x + area.w - 1, w: 1, ..area }, chrome::mix(surface, border, 0xa0));
    let Some(change) = aid.row.map(|row| row.change) else { return };
    let width = aid.metrics.indicator.min(area.w);
    let x = area.x + area.w - width;
    if change.changed {
        canvas.fill(Rect { x, w: width, ..area }, theme_ui::rgb(theme, UiRole::Changed));
    }
    // A small arrow head points at the gap where lines are missing. Each of
    // the two rows beside the gap paints its half.
    let color = theme_ui::rgb(theme, UiRole::Deleted);
    let height = (2 * width).min(area.h);
    for step in 0..height {
        let w = (2 * width * (height - step)).div_ceil(height).min(area.w);
        let x = area.x + area.w - w;
        if change.deleted_above {
            canvas.fill(Rect { x, y: area.y + step, w, h: 1 }, color);
        }
        if change.deleted_below {
            canvas.fill(Rect { x, y: area.y + area.h - 1 - step, w, h: 1 }, color);
        }
    }
}

/// Guides stand in leading blanks only, so they never cross a glyph.
/// `text` starts at the first text column and ends where text is clipped.
pub(super) fn guides(canvas: &mut Canvas, theme: &Theme, text: Rect, cw: usize, aid: Aid<'_>) {
    let Some(guides) = aid.row.map(|row| row.guides) else { return };
    for level in 0..guides.levels {
        let Some(column) = (usize::from(level) * aid.tab).checked_sub(guides.hidden as usize) else { continue };
        let x = column * cw;
        if x >= text.w {
            break;
        }
        let role = if guides.active == Some(level) { UiRole::ActiveIndentGuide } else { UiRole::IndentGuide };
        canvas.fill(Rect { x: text.x + x, w: aid.metrics.line, ..text }, theme_ui::rgb(theme, role));
    }
}

/// The cells of the other places of a word, found in one walk over the row.
pub(super) struct HitSpans<'a> {
    hits: &'a [Range<u64>],
    color: u32,
    pub spans: Vec<BgSpan>,
}
impl<'a> HitSpans<'a> {
    pub fn new(theme: &Theme, aid: Aid<'a>) -> Self {
        let hits = aid.row.map_or(&[][..], |row| &row.occurrences);
        Self { hits, color: theme_ui::rgb(theme, UiRole::Occurrence), spans: Vec::new() }
    }
    pub fn is_done(&self) -> bool {
        self.hits.is_empty()
    }
    /// The next cell of the row: its bytes from the row start and its columns.
    pub fn cell(&mut self, source: Range<u64>, columns: Range<usize>) {
        while self.hits.first().is_some_and(|hit| hit.end <= source.start) {
            self.hits = &self.hits[1..];
        }
        if columns.is_empty() || self.hits.first().is_none_or(|hit| hit.start >= source.end) {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if last.end == columns.start => last.end = columns.end,
            _ => self.spans.push(BgSpan { start: columns.start, end: columns.end, color: self.color }),
        }
    }
}

/// Changes since the last save over the whole file, beside the scrollbar.
/// An empty line range is a place where lines were deleted.
pub(super) fn signal<'a>(
    canvas: &mut Canvas,
    theme: &Theme,
    area: Rect,
    changes: impl Iterator<Item = &'a Range<u64>>,
    lines: u64,
) {
    if area.h == 0 || lines == 0 {
        return;
    }
    let least = area.w.min(area.h);
    let place = |line: u64| (u128::from(line) * area.h as u128 / u128::from(lines)) as usize;
    let mut drawn = None;
    for change in changes {
        let y = place(change.start).min(area.h - least);
        let end = place(change.end).max(y + least).min(area.h);
        // Many changes share a pixel in a long file; paint each place once.
        let mark = (y, end, change.is_empty());
        if drawn == Some(mark) {
            continue;
        }
        drawn = Some(mark);
        let role = if change.is_empty() { UiRole::Deleted } else { UiRole::Changed };
        canvas.fill(Rect { y: area.y + y, h: end - y, ..area }, theme_ui::rgb(theme, role));
    }
}

impl App {
    /// Update the aids of the rows on screen; returns the rows to draw again.
    pub(super) fn sync_aids(&mut self, scroll: i64) -> Vec<usize> {
        if self.view.hex_active() || self.logs.owns_body() || self.view.compare.open {
            return self.aids.clear();
        }
        let document = self.view.active_id().0;
        let revision = self.view.editor().map_or(0, |editor| editor.document().revision());
        let searching =
            self.search_panel.is_open() || !self.search_panel.visible_hits(self.view.active_id(), revision).is_empty();
        let options = AidOptions {
            guides: self.settings.editor.indent_guides,
            occurrences: self.settings.editor.highlight_occurrences && !searching,
            columns: self.columns() as usize,
        };
        let mut aids = std::mem::take(&mut self.aids);
        let changed = if !self.wrap_owns_text() {
            aids.update_lines(&self.view, document, options, scroll)
        } else if let (Some(page), Some(editor)) = (self.wrap_page(), self.view.editor()) {
            aids.update_page(editor, document, page, options, scroll)
        } else {
            // The next page is on its way and brings its own rows.
            Vec::new()
        };
        self.aids = aids;
        changed
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const CH: usize = 16;

    /// The production App without a window; its grid falls back to 8 x 16.
    pub(crate) fn app(text: &str, rows: usize) -> App {
        let (mut app, receiver) = crate::search_ui::host_dispatch_tests::host(text);
        // Wakes are not needed here, but the channel must outlive the App.
        std::mem::forget(receiver);
        let chrome = app.ui.menu + app.ui.tabs + app.ui.status + app.ui.bar;
        app.size = (600, chrome + rows * CH);
        app.view.set_rows(rows);
        select(&mut app, 0, 0);
        app.pending = Damage::default();
        app
    }
    pub(crate) fn select(app: &mut App, anchor: u64, head: u64) {
        let cursor = kwil_view_model::Cursor { anchor, head, desired_column: None };
        let damage = app.view.editor_mut().unwrap().set_cursors(vec![cursor], 0).unwrap();
        let damage = app.view.refresh_after_cursor(damage);
        app.apply(damage);
    }

    #[test]
    fn typing_closes_brackets_and_a_composed_one_stays_single() {
        let mut app = app("", 4);
        let content = |app: &App| {
            let mut bytes = Vec::new();
            app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        app.edit(input::Action::Text("(".into()));
        assert_eq!(content(&app), "()");
        app.edit(input::Action::Command("edit.backspace"));
        assert_eq!(content(&app), "");
        let destination = ime::capture(&app.view, true);
        ime::commit(&mut app.view, destination, "(".into(), std::time::Duration::ZERO);
        assert_eq!(content(&app), "(");
        app.edit(input::Action::Command("edit.selectAll"));
        app.edit(input::Action::Command("edit.sortLinesAscending"));
        app.edit(input::Action::Command("edit.lowerCase"));
        assert_eq!(content(&app), "(", "commands without an effect change nothing");
        assert!(!app.view.notice().contains("not implemented"));

        app.view.editor_mut().unwrap().set_language(Some("markdown".into()));
        assert!(app.dispatch_markdown("view.markdownPreview"));
        assert!(app.dispatch_format("edit.upperCase"), "the preview is read-only for text of any size");
        assert_eq!(app.view.notice(), "Switch to Text or Split to edit");
    }

    #[test]
    fn only_rows_with_a_new_look_are_drawn_again() {
        let mut app = app("fn a {\n    word\n    other\n}\nplain\nword\nlast", 8);
        app.sync_aids(0);
        app.pending = Damage::default();
        select(&mut app, 26, 26);
        let mut rows = app.pending.rows.clone();
        rows.sort_unstable();
        rows.dedup();
        assert!(!rows.contains(&5) && !rows.contains(&6), "a caret step leaves the other rows alone: {rows:?}");
        app.pending = Damage::default();
        select(&mut app, 11, 15);
        assert!(app.pending.rows.contains(&5) && !app.pending.full, "the other place of the word");
        assert!(!app.pending.rows.contains(&4) && !app.pending.rows.contains(&6));
        app.settings.editor.highlight_occurrences = false;
        app.settings.editor.indent_guides = false;
        app.pending = Damage::default();
        app.apply(Damage { status: true, ..Default::default() });
        assert!(app.pending.rows.contains(&5) && app.pending.rows.contains(&1));
        assert_eq!(app.aids.row(1).unwrap().guides.levels, 0);
    }

    fn paint(
        view: &View,
        font: &mut Font,
        rows: usize,
        aids: &kwil_view_model::editing_aids::EditingAids,
    ) -> (Vec<u32>, usize) {
        let (width, metrics) = (40 * font.cw + BAR, chrome::Metrics::default());
        let mut pixels = vec![0x123456; width * rows * font.ch];
        for row in 0..rows {
            let paint = RowPaint {
                gutter_cols: 7,
                pad_left: 0,
                caret_w: 2,
                caret_ins: 0,
                show_whitespace: false,
                active_cursor_row: Some(0),
                bracket_pair: None,
                search_panel: None,
                workspace: None,
                aid: Aid { row: aids.row(row), tab: 4, metrics: &metrics },
            };
            draw_row_polished(&mut pixels, width, font, view, row, 0, &[], &paint);
        }
        (pixels, width)
    }

    #[test]
    fn rows_paint_guides_words_marks_and_a_gutter_down_to_the_end() {
        let Some(mut font) = Font::load(14.0) else { return };
        let app = {
            let mut app = app("word {\n        word\n}", 5);
            select(&mut app, 0, 4);
            app
        };
        let (pixels, width) = paint(&app.view, &mut font, 5, &app.aids);
        let theme = &theme_ui::chrome();
        let color = |role| theme_ui::rgb(theme, role);
        let (cw, ch) = (font.cw, font.ch);
        let text = 7 * cw;
        let pixel = |row: usize, x: usize| pixels[(row * ch) * width + x];
        assert_eq!(pixel(1, text), color(UiRole::ActiveIndentGuide));
        assert_eq!(pixel(1, text + 4 * cw), color(UiRole::IndentGuide));
        assert_eq!(pixel(1, text + 4 * cw + 1), color(UiRole::Background), "a guide is one line wide");
        assert_eq!(pixel(1, text + 8 * cw), color(UiRole::Occurrence));
        assert_ne!(color(UiRole::Occurrence), color(UiRole::Selection));
        for row in 0..5 {
            assert_eq!(pixel(row, 1), color(UiRole::GutterBackground), "row {row}");
            assert_ne!(pixel(row, text - 1), color(UiRole::Background), "the hairline goes on in row {row}");
        }
        let blank = &pixels[4 * ch * width..5 * ch * width];
        let numbers = blank.chunks(width).flat_map(|line| &line[..text - 1]);
        assert!(numbers.copied().all(|pixel| pixel == color(UiRole::GutterBackground)), "no number past the end");
        assert_eq!(pixel(0, width - 1), color(UiRole::LineHighlight), "the band covers the whole row");
    }

    #[test]
    fn hits_become_spans_in_one_walk_over_the_row() {
        let theme = &Theme::builtin(kwil_core_commands::theme::Scheme::Dark);
        let aids = RowAids { occurrences: vec![0..6, 8..9, 40..41], ..Default::default() };
        let metrics = chrome::Metrics::default();
        let mut spans = HitSpans::new(theme, Aid { row: Some(&aids), tab: 4, metrics: &metrics });
        // Two wide characters, a tab of three columns, then plain text.
        for (source, columns) in [(0..3, 0..2), (3..6, 2..4), (6..7, 4..7), (7..8, 7..8), (8..9, 8..9), (9..10, 9..10)]
        {
            spans.cell(source, columns);
        }
        let found: Vec<_> = spans.spans.iter().map(|span| span.start..span.end).collect();
        assert_eq!((found, spans.is_done()), (vec![0..4, 8..9], false), "the hit right of the window is left alone");
    }

    #[test]
    fn change_marks_and_the_signal_strip_show_changed_and_missing_lines() {
        let theme = &Theme::builtin(kwil_core_commands::theme::Scheme::Light);
        let metrics = chrome::Metrics::default();
        let (changed, deleted) = (theme_ui::rgb(theme, UiRole::Changed), theme_ui::rgb(theme, UiRole::Deleted));
        let draw = |change: kwil_view_model::LineChange| {
            let aids = RowAids { change, ..Default::default() };
            let mut pixels = vec![0; 30 * 16];
            let aid = Aid { row: Some(&aids), tab: 4, metrics: &metrics };
            gutter(&mut Canvas::new(&mut pixels, 30), theme, Rect { x: 0, y: 0, w: 30, h: 16 }, aid);
            pixels
        };
        let pixels = draw(kwil_view_model::LineChange { changed: true, ..Default::default() });
        assert!((0..16).all(|y| pixels[y * 30 + 27..y * 30 + 30].iter().all(|pixel| *pixel == changed)));
        assert_ne!(pixels[26], changed);
        let pixels = draw(kwil_view_model::LineChange { deleted_above: true, ..Default::default() });
        assert_eq!((pixels[29], pixels[15 * 30 + 29] == deleted), (deleted, false));
        let pixels = draw(kwil_view_model::LineChange { deleted_below: true, ..Default::default() });
        assert_eq!((pixels[29] == deleted, pixels[15 * 30 + 29]), (false, deleted));

        // 100 lines on 200 pixels: line 50 is at 100, the last line at the end.
        let mut pixels = vec![0; 3 * 200];
        let area = Rect { x: 0, y: 0, w: 3, h: 200 };
        signal(&mut Canvas::new(&mut pixels, 3), theme, area, [50..51, 99..99].iter(), 100);
        assert_eq!((pixels[99 * 3], pixels[100 * 3], pixels[102 * 3], pixels[103 * 3]), (0, changed, changed, 0));
        assert_eq!(pixels[199 * 3], deleted, "marks at the end stay inside the strip");
    }
}
