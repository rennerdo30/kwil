//! Multiple cursors with the mouse. Alt+click adds or removes a cursor,
//! Alt+drag selects a rectangle and Shift+Alt+drag starts it at the caret.
use super::*;
use kwil_view_model::visual_rows::CaretAffinity;

const EDGE_SCROLL: std::time::Duration = std::time::Duration::from_millis(50);
const EDGE_SCROLL_MAX_ROWS: usize = 8;

/// A column selection being dragged, in logical lines and display columns.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxDrag {
    anchor: (u64, u64),
    /// The same place as a byte of the text and a cell on screen.
    start: (u64, usize),
    /// Where the rectangle ends now; `None` until the pointer leaves its cell.
    head: Option<(u64, u64)>,
    /// Pointer position to follow. It waits here while a wrapped page is
    /// prepared, even if the button is released before the page arrives.
    pub pointer: Option<(usize, usize)>,
    revision: u64,
}

/// The text position under the pointer. The column can lie past the line end.
struct BoxPoint {
    line: u64,
    column: u64,
    byte: u64,
    row: usize,
    cell: usize,
}

impl App {
    /// Alt starts a cursor or a rectangle; with Shift it starts at the caret.
    pub(super) fn box_press(&mut self) {
        self.click_count.clear();
        self.selecting = false;
        self.box_drag = None;
        self.wrap_sync_live();
        if self.wrap_owns_text() && !self.wrap_mutation_allowed() {
            return;
        }
        let Some(editor) = self.view.editor() else { return };
        let head = editor.primary_cursor().head;
        let caret = self.box_position(head, Default::default());
        let revision = editor.document().revision();
        let point = match self.box_point(self.pointer).transpose() {
            Ok(Some(point)) => point,
            Ok(None) => return,
            Err(error) => return self.box_error(error),
        };
        if self.mods.shift_key() {
            match caret {
                Ok(anchor) => {
                    let cell = self.wrap_caret(head, Default::default()).map_or(0, |point| usize::from(point.cell));
                    let start = (head, cell);
                    self.box_drag = Some(BoxDrag { anchor, start, head: None, pointer: None, revision });
                }
                Err(error) => return self.box_error(error),
            }
            self.selecting = true;
            self.box_extend();
            return;
        }
        let (anchor, start) = ((point.line, point.column), (point.byte, point.cell));
        self.box_drag = Some(BoxDrag { anchor, start, head: None, pointer: None, revision });
        self.selecting = true;
        let result = self.view.editor_mut().expect("checked editor").toggle_cursor(point.byte);
        self.box_publish(result);
    }

    /// Put the caret under the pointer at once. The wrapped view otherwise
    /// leaves that to its worker, and the word or line selection that comes
    /// next would be refused until it answers.
    pub(super) fn place_click(&mut self) {
        self.wrap_sync_live();
        if !self.wrap_owns_text() {
            return self.place_caret(false);
        }
        if let Some(Ok(point)) = self.box_point(self.pointer)
            && let Some(editor) = self.view.editor_mut()
        {
            let result = editor.set_cursors(vec![kwil_view_model::Cursor::caret(point.byte)], 0);
            self.box_publish(result);
        }
    }

    /// Follow the pointer with the rectangle.
    pub(super) fn box_extend(&mut self) {
        if let Some(drag) = &mut self.box_drag {
            drag.pointer = Some(self.pointer);
            self.box_follow();
        }
    }

    /// Also called when a wrapped page arrives.
    pub(super) fn box_follow(&mut self) {
        let Some((drag, pointer)) = self.box_drag.and_then(|drag| Some((drag, drag.pointer?))) else { return };
        self.wrap_sync_live();
        let revision = self.view.editor().map(|editor| editor.document().revision());
        if revision.is_some_and(|revision| revision != drag.revision) {
            self.box_drag = None;
            return;
        }
        let point = match self.box_point(pointer).transpose() {
            Ok(Some(point)) => point,
            Ok(None) => return,
            Err(error) => {
                self.box_drag = Some(BoxDrag { pointer: None, ..drag });
                return self.box_error(error);
            }
        };
        let head = (point.line, point.column);
        let still = drag.head == Some(head) || (drag.head.is_none() && head == drag.anchor);
        self.box_drag = Some(BoxDrag { head: if still { drag.head } else { Some(head) }, pointer: None, ..drag });
        if still {
            return;
        }
        let visual = self.visual_rectangle(drag, &point);
        let editor = self.view.editor_mut().expect("point needs an editor");
        let result = if let Some((cursors, primary)) = visual {
            editor.set_cursors(cursors, primary)
        } else {
            let column_selection = Some((drag.anchor.0, drag.anchor.1, head.0, head.1));
            let args = CommandArgs { column_selection, ..Default::default() };
            editor.execute("edit.columnSelection", &args, 1).map(|result| result.damage)
        };
        self.box_publish(result);
    }

    /// In the wrapped view the rectangle covers the rows on screen, one cursor
    /// for each. Once its start has scrolled away it counts whole lines.
    fn visual_rectangle(&self, drag: BoxDrag, head: &BoxPoint) -> Option<(Vec<kwil_view_model::Cursor>, usize)> {
        if !self.wrap_owns_text() {
            return None;
        }
        let page = self.wrap_page()?;
        let start = page.source_to_screen(drag.start.0, Default::default())?.row;
        let cursors = (start.min(head.row)..=start.max(head.row))
            .map(|row| {
                let byte = |cell| page.hit_test(row, cell).map(|point| point.byte);
                Some(kwil_view_model::Cursor {
                    anchor: byte(drag.start.1)?,
                    head: byte(head.cell)?,
                    desired_column: None,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some((cursors, head.row.saturating_sub(start)))
    }

    fn box_publish(&mut self, result: std::io::Result<Damage>) {
        match result {
            Ok(damage) => {
                let damage = self.view.refresh_after_cursor(damage);
                let damage = self.wrap_model_damage(damage);
                self.apply(damage);
            }
            Err(error) => self.box_error(error),
        }
    }
    fn box_error(&mut self, error: std::io::Error) {
        let damage = self.view.set_notice(error.to_string());
        self.apply(damage);
    }

    fn grid(&self) -> (usize, usize) {
        self.font.as_ref().map_or((8, 16), |font| (font.cw.max(1), font.ch.max(1)))
    }

    /// Zero-based line and column. The wrapped page knows them for its rows. So
    /// far into a line that nobody counts its columns, bytes take their place.
    fn box_position(&self, byte: u64, affinity: CaretAffinity) -> std::io::Result<(u64, u64)> {
        let on_page = self.wrap_page().filter(|_| self.wrap_owns_text()).and_then(|page| {
            let point = page.source_to_screen(byte, affinity)?;
            Some((page.rows().get(point.row)?.logical_line, page.logical_column(point)?))
        });
        let editor = self.view.editor().expect("a point needs an editor");
        match on_page {
            Some(position) => Ok(position),
            None => editor.position_at(byte).or_else(|_| editor.byte_position(byte)),
        }
    }

    fn box_point(&self, pointer: (usize, usize)) -> Option<std::io::Result<BoxPoint>> {
        self.view.editor()?;
        let body = self.body_area();
        let (cw, ch) = self.grid();
        let row = pointer.1.saturating_sub(body.y) / ch;
        let cell = pointer.0.saturating_sub(body.x + self.text_start_px(cw)) / cw;
        // The nearest grid position at or before the pointer, the byte a click
        // means there, and the cells between them.
        let (row, byte, affinity, past) = if self.wrap_owns_text() {
            let page = self.wrap_page()?;
            let row = row.min(page.rows().len().checked_sub(1)?);
            let hit = page.hit_test(row, cell)?;
            let before = match page.atoms(row).iter().find(|atom| cell < usize::from(atom.cells.end)) {
                Some(atom) => atom.cells.start,
                None => page.atoms(row).last().map_or(0, |atom| atom.cells.end),
            };
            (row, hit.byte, hit.affinity, cell.saturating_sub(usize::from(before)))
        } else {
            let last = self.view.line_count()?.saturating_sub(self.view.top() + 1);
            let row = row.min(self.view.rows().saturating_sub(1)).min(usize::try_from(last).unwrap_or(usize::MAX));
            let start = self.view.line_source(row)?.start;
            let cells = text::cells(
                self.view.line(row)?,
                self.columns() as usize + 1,
                usize::from(self.settings.editor.tab_size),
            );
            let byte = start + hit::byte_at(&cells, cell) as u64;
            let past = match cells.iter().find(|item| cell < item.column + item.width) {
                Some(item) => cell - item.column,
                // A line shorter than the horizontal scroll starts further left.
                None => {
                    cell - cells.last().map_or(0, |item| item.column + item.width).min(cell)
                        + self.horizontal.saturating_sub(self.view.line_offset(row)) as usize
                }
            };
            (row, byte, Default::default(), past)
        };
        Some(self.box_position(byte, affinity).map(|(line, column)| {
            let column = column + past as u64;
            BoxPoint { line, column, byte, row, cell }
        }))
    }

    /// Rows and columns to scroll by while a rectangle is dragged outside the
    /// text. Zero once the pointer is back inside, the button is released, or
    /// the text ends there.
    fn edge_distance(&self) -> (i64, i64) {
        if !self.selecting || self.box_drag.is_none() {
            return (0, 0);
        }
        let body = self.body_area();
        let (cw, ch) = self.grid();
        let outside = |at: usize, start: usize, end: usize, cell: usize| {
            let steps = |distance: usize| (1 + distance / cell).min(EDGE_SCROLL_MAX_ROWS) as i64;
            if at < start {
                -steps(start - at)
            } else if at >= end {
                steps(at - end)
            } else {
                0
            }
        };
        let rows = outside(self.pointer.1, body.y, body.y + self.text_rows() * ch, ch);
        if self.wrap_owns_text() {
            // While a page is prepared its arrival drives the next step.
            let more = self.wrap_page().is_some_and(|page| if rows > 0 { !page.at_end } else { !page.at_start });
            return (if more { rows } else { 0 }, 0);
        }
        let end = self.view.line_count().unwrap_or(0).saturating_sub(self.view.rows() as u64);
        let more = if rows > 0 { self.view.top() < end } else { self.view.top() > 0 };
        let left = body.x + self.text_start_px(cw);
        let columns = outside(self.pointer.0, left, left + self.columns() as usize * cw, cw);
        let wider = if columns > 0 { self.horizontal < self.bars().1.maximum } else { self.horizontal > 0 };
        (if more { rows } else { 0 }, if wider { columns } else { 0 })
    }

    /// One step per wake while the pointer stays outside, then no timer.
    pub(super) fn edge_scroll(&mut self, now: std::time::Instant) {
        let (rows, columns) = self.edge_distance();
        if (rows, columns) == (0, 0) {
            self.edge_scroll_at = None;
            return;
        }
        let due = *self.edge_scroll_at.get_or_insert(now + EDGE_SCROLL);
        if now < due {
            return;
        }
        self.edge_scroll_at = Some(now + EDGE_SCROLL);
        if self.wrap_owns_text() {
            // The page that arrives next extends the rectangle.
            if let Some(drag) = &mut self.box_drag {
                drag.pointer = Some(self.pointer);
            }
            self.wrap_scroll_rows(rows, 0);
            return;
        }
        if rows != 0 {
            let damage = self.view.scroll(rows);
            self.apply(damage);
        }
        if columns != 0 {
            let maximum = self.bars().1.maximum;
            self.scroll_bar(false, self.horizontal.saturating_add_signed(columns).min(maximum));
        }
        self.box_extend();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aids_ui::tests::{CH, app, select};
    use kwil_core_commands::Preset;
    use std::time::Instant;

    const CW: usize = 8;

    fn at(app: &mut App, row: usize, column: usize) {
        let body = app.body_area();
        app.pointer = (body.x + app.text_start_px(CW) + column * CW + 1, body.y + row * CH + 1);
    }
    fn drag(app: &mut App, from: (usize, usize), to: (usize, usize)) {
        at(app, from.0, from.1);
        app.box_press();
        at(app, to.0, to.1);
        app.box_extend();
    }
    fn heads(app: &App) -> Vec<u64> {
        app.view.editor().unwrap().cursors().iter().map(|cursor| cursor.head).collect()
    }
    fn content(app: &App) -> String {
        let mut bytes = Vec::new();
        app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn insert(app: &mut App, text: &str) {
        app.selecting = false;
        app.edit(input::Action::Text(text.into()));
    }

    #[test]
    fn alt_click_adds_and_removes_cursors_in_every_keymap() {
        for preset in [Preset::VsCode, Preset::NotepadPlusPlus, Preset::Vim] {
            let mut app = app("one\ntwo\nthree", 5);
            app.settings.keymap = preset;
            for (row, column, want) in [(1, 1, vec![0, 5]), (2, 9, vec![0, 5, 13]), (1, 1, vec![0, 13])] {
                at(&mut app, row, column);
                app.box_press();
                app.selecting = false;
                assert_eq!(heads(&app), want, "{preset:?}");
            }
            for (row, column) in [(0, 0), (2, 9)] {
                at(&mut app, row, column);
                app.box_press();
            }
            assert_eq!(heads(&app).len(), 1, "the last cursor stays");
        }
    }

    #[test]
    fn alt_drag_selects_a_rectangle_over_tabs_wide_text_and_short_lines() {
        let mut app = app("abcdefgh\n\tXY\n日本語字\nab\nabcdefgh", 6);
        drag(&mut app, (0, 4), (4, 6));
        let editor = app.view.editor().unwrap();
        let text = content(&app);
        let picked: Vec<_> = editor
            .cursors()
            .iter()
            .map(|cursor| &text[cursor.selection().start as usize..cursor.selection().end as usize])
            .collect();
        assert_eq!(picked, ["ef", "XY", "語", "", "ef"]);
        // Dragging back above the start mirrors it; the start stays put.
        at(&mut app, 0, 2);
        app.box_extend();
        assert_eq!(app.view.editor().unwrap().cursors().len(), 1);
        assert_eq!(app.view.editor().unwrap().primary_cursor().selection(), 2..4);
        drag(&mut app, (0, 4), (4, 4));
        insert(&mut app, "|");
        assert_eq!(content(&app), "abcd|efgh\n\t|XY\n日本|語字\nab  |\nabcd|efgh", "short lines are filled up");
        app.edit(input::Action::Command("edit.undo"));
        assert_eq!(content(&app), text, "one undo step");
    }

    #[test]
    fn shift_alt_drag_extends_from_the_caret() {
        let mut app = app("abcdef\nabcdef\nabcdef", 5);
        select(&mut app, 2, 2);
        app.mods = ModifiersState::ALT | ModifiersState::SHIFT;
        at(&mut app, 2, 5);
        app.box_press();
        assert_eq!(heads(&app), [5, 12, 19]);
        assert!(app.view.editor().unwrap().cursors().iter().all(|cursor| cursor.head - cursor.anchor == 3));
        at(&mut app, 1, 4);
        app.box_extend();
        assert_eq!(heads(&app), [4, 11]);
    }

    #[test]
    fn a_rectangle_counts_columns_from_the_line_start_after_horizontal_scroll() {
        let long = "0123456789".repeat(12);
        let mut app = app(&format!("{long}\nshort\n{long}"), 5);
        app.scroll_bar(false, 50);
        assert_eq!(app.horizontal, 50);
        drag(&mut app, (0, 3), (2, 7));
        let columns: Vec<_> =
            app.view.editor().unwrap().cursors().iter().map(|cursor| (cursor.anchor, cursor.head)).collect();
        assert_eq!(columns, [(53, 57), (126, 126), (180, 184)]);
        assert_eq!(app.horizontal, 50, "a short line under the pointer does not move the view");
    }

    #[test]
    fn alt_click_works_far_into_a_very_long_line() {
        let far = 80_000;
        let mut app = app(&format!("{}\nend", "x".repeat(2 * far)), 3);
        app.scroll_bar(false, far as u64);
        at(&mut app, 0, 5);
        app.box_press();
        assert_eq!(heads(&app), [0, far as u64 + 5], "{}", app.view.notice());
    }

    #[test]
    fn dragging_outside_scrolls_step_by_step_and_leaves_no_timer() {
        let text = (0..30).map(|n| format!("line {n:02}")).collect::<Vec<_>>().join("\n");
        let mut app = app(&text, 5);
        drag(&mut app, (1, 2), (3, 4));
        let mut now = Instant::now();
        app.edge_scroll(now);
        assert!(app.edge_scroll_at.is_none(), "inside the text nothing runs");
        at(&mut app, 5, 4);
        app.box_extend();
        app.edge_scroll(now);
        assert_eq!((app.view.top(), app.edge_scroll_at), (0, Some(now + EDGE_SCROLL)));
        for _ in 0..60 {
            now += EDGE_SCROLL;
            app.edge_scroll(now);
        }
        assert_eq!(app.view.top(), 25, "it runs to the end of the file");
        assert_eq!(app.view.editor().unwrap().cursors().len(), 29);
        assert!(app.edge_scroll_at.is_none(), "and stops there");
        at(&mut app, 0, 4);
        app.pointer.1 = 0;
        app.edge_scroll(now);
        app.edge_scroll(now + EDGE_SCROLL);
        assert!(app.view.top() < 25, "above the text it scrolls back");
        app.selecting = false;
        app.edge_scroll(now + 2 * EDGE_SCROLL);
        assert!(app.edge_scroll_at.is_none(), "releasing the button ends it");
    }
}
