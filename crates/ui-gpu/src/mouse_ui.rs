//! Selecting with the mouse. Alt+click adds or removes a cursor, Alt+drag
//! selects a rectangle and Shift+Alt+drag starts it at the caret. Any drag
//! scrolls while the pointer is outside the text.
use super::*;
use kwil_view_model::visual_rows::CaretAffinity;

const EDGE_SCROLL: std::time::Duration = std::time::Duration::from_millis(50);
/// Rows or columns in one step.
const EDGE_SCROLL_MAX: usize = 8;

/// A column selection being dragged, in logical lines and display columns.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxDrag {
    anchor: (u64, u64),
    /// The same place as a byte of the text and a cell on screen.
    start: (u64, usize),
    /// Where the rectangle ends now; `None` until the pointer leaves its cell.
    head: Option<(u64, u64)>,
    /// Pointer position to follow. It waits here while a wrapped page is prepared.
    pub pointer: Option<(usize, usize)>,
    /// That page is a scroll step, so it no longer counts after the release.
    step: bool,
    revision: u64,
}

/// The press that may become a drag.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TextDrag {
    from: (usize, usize),
    /// The pointer really left the place of the press. Until then it is a
    /// click: no rectangle starts and nothing scrolls, however long it takes.
    moved: bool,
    /// Pointer position and document revision for the wrapped page that is
    /// being prepared.
    follow: Option<((usize, usize), u64)>,
    /// Where the pointer was when a step moved nothing: no more steps there.
    stuck: Option<(usize, usize)>,
}
impl TextDrag {
    pub fn at(from: (usize, usize)) -> Self {
        Self { from, ..Default::default() }
    }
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
    /// Whether the pointer belongs to the text: nothing lies over it there.
    fn text_has_pointer(&self) -> bool {
        matches!(self.surface_at(self.pointer), Layer::Page | Layer::Logs)
    }

    /// The left button goes down in the text or on its scrollbars.
    pub(super) fn text_press(&mut self) {
        if !self.text_has_pointer() {
            return;
        }
        self.pointer_down();
        let body = self.body_area();
        if self.drag.is_none()
            && body.contains(self.pointer.0, self.pointer.1)
            && self.pointer.0 - body.x < body.width.saturating_sub(self.ui.bar)
            && self.pointer.1 - body.y < self.bars().0.length
        {
            self.box_drag = None;
            self.text_drag = mouse_ui::TextDrag::at(self.pointer);
            // Ctrl+Alt is AltGr on many keyboards, so it stays an ordinary click.
            if self.mods.alt_key() && !self.mods.control_key() && !self.view.hex_active() {
                self.box_press();
            } else if self.mods.shift_key() || self.view.hex_active() {
                self.click_count.clear();
                self.selecting = !self.view.hex_active() || !self.view.document_busy(self.view.active_id());
                self.place_caret(self.mods.shift_key());
            } else {
                let slop = self.click_slop();
                let clicks = self.click_count.register(std::time::Instant::now(), self.pointer, slop);
                match clicks {
                    2 => {
                        self.selecting = false;
                        self.place_click();
                        self.edit(input::Action::Command("edit.selectWord"));
                    }
                    3 => {
                        self.selecting = false;
                        self.place_click();
                        self.edit(input::Action::Command("edit.selectLine"));
                    }
                    _ => {
                        self.selecting = true;
                        self.place_caret(false);
                    }
                }
            }
        } else {
            self.click_count.clear();
        }
    }

    /// The pointer moves with the button down.
    pub(super) fn text_drag_to(&mut self) {
        if !self.text_has_pointer() {
            self.text_release();
        } else if self.box_drag.is_some() {
            self.box_extend();
        } else {
            self.text_extend();
            // A wrapped selection arrives later; until then this is the old one.
            let selected =
                !self.wrap_owns_text() && self.view.editor().is_some_and(|editor| !editor.primary_cursor().is_caret());
            self.click_count.drag(self.pointer, self.click_slop(), selected);
        }
    }

    /// The button is up. Nothing of the drag may happen after this.
    pub(super) fn text_release(&mut self) {
        self.selecting = false;
        self.edge_scroll_at = None;
        // The last place of a quick rectangle still counts. A scroll step does not.
        let rectangle = self.box_drag.as_mut().filter(|drag| drag.step).and_then(|drag| drag.pointer.take());
        if self.text_drag.follow.take().is_some() || rectangle.is_some() {
            self.wrap_drag_cancel();
        }
    }

    /// Alt starts a cursor or a rectangle; with Shift it starts at the caret.
    pub(super) fn box_press(&mut self) {
        self.click_count.clear();
        self.selecting = false;
        self.box_drag = None;
        self.text_drag = TextDrag::at(self.pointer);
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
                    self.box_drag = Some(BoxDrag { anchor, start, head: None, pointer: None, step: false, revision });
                }
                Err(error) => return self.box_error(error),
            }
            self.selecting = true;
            self.box_to(self.pointer);
            return;
        }
        let (anchor, start) = ((point.line, point.column), (point.byte, point.cell));
        self.box_drag = Some(BoxDrag { anchor, start, head: None, pointer: None, step: false, revision });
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

    pub(super) fn several_cursors(&self) -> bool {
        !self.view.hex_active() && self.view.editor().is_some_and(|editor| editor.cursors().len() > 1)
    }

    /// Whether the pointer has left the place of the press.
    fn drag_moved(&mut self) -> bool {
        let ((x, y), slop) = (self.text_drag.from, self.click_slop());
        self.text_drag.moved |= self.pointer.0.abs_diff(x) > slop || self.pointer.1.abs_diff(y) > slop;
        self.text_drag.moved
    }

    /// Follow the pointer with an ordinary selection.
    pub(super) fn text_extend(&mut self) {
        self.drag_moved();
        let waiting = self.wrap_waiting();
        if let Some((pointer, _)) = self.text_drag.follow.as_mut().filter(|_| waiting) {
            // The page being prepared puts the selection there.
            *pointer = self.pointer;
            return;
        }
        self.text_drag.follow = None;
        self.place_caret(true);
    }

    /// Extend an ordinary selection to the wrapped page that just arrived.
    pub(super) fn text_follow(&mut self) {
        let Some((pointer, revision)) = self.text_drag.follow.filter(|_| !self.wrap_waiting()) else { return };
        self.wrap_sync_live();
        let Some(editor) = self.view.editor().filter(|_| self.selecting && self.wrap_owns_text()) else {
            self.text_drag.follow = None;
            return;
        };
        if editor.document().revision() != revision {
            self.text_drag.follow = None;
            return;
        }
        let anchor = editor.primary_cursor().anchor;
        let Some(Ok(point)) = self.box_point(pointer) else { return };
        self.text_drag.follow = None;
        let cursor = kwil_view_model::Cursor { anchor, head: point.byte, desired_column: None };
        let result = self.view.editor_mut().expect("checked editor").set_cursors(vec![cursor], 0);
        self.box_publish(result);
    }

    /// Follow the pointer with the rectangle.
    pub(super) fn box_extend(&mut self) {
        if self.drag_moved() {
            self.box_to(self.pointer);
        }
    }
    fn box_to(&mut self, pointer: (usize, usize)) {
        if let Some(drag) = &mut self.box_drag {
            drag.pointer = Some(pointer);
            self.box_follow();
        }
    }

    /// Also called when a wrapped page arrives.
    pub(super) fn box_follow(&mut self) {
        let ready = !self.wrap_waiting() && (self.selecting || self.box_drag.is_some_and(|drag| !drag.step));
        let Some((drag, pointer)) = self.box_drag.filter(|_| ready).and_then(|drag| Some((drag, drag.pointer?))) else {
            return;
        };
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
                self.box_drag = Some(BoxDrag { pointer: None, step: false, ..drag });
                return self.box_error(error);
            }
        };
        let head = (point.line, point.column);
        let still = drag.head == Some(head) || (drag.head.is_none() && head == drag.anchor);
        let head_now = if still { drag.head } else { Some(head) };
        self.box_drag = Some(BoxDrag { head: head_now, pointer: None, step: false, ..drag });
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

    /// Width and height of a character cell.
    pub(super) fn grid(&self) -> (usize, usize) {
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

    /// Rows to scroll by while a selection is dragged outside the text, and the
    /// line byte the window then starts at. Nothing once the pointer is back
    /// inside, the button is released, or there is no more text that way.
    fn edge_step(&self) -> (i64, Option<u64>) {
        let nothing = (0, None);
        let other_body = self.view.hex_active()
            || self.view.compare.open
            || self.logs.owns_body()
            || self.markdown_mode() == markdown_ui::Mode::Preview;
        if !self.selecting
            || !self.text_drag.moved
            || self.text_drag.stuck == Some(self.pointer)
            || self.box_drag.is_none() && other_body
            || !self.text_has_pointer()
        {
            return nothing;
        }
        let body = self.body_area();
        let (cw, ch) = self.grid();
        let outside = |at: usize, start: usize, end: usize, cell: usize| {
            let steps = |distance: usize| (1 + distance / cell).min(EDGE_SCROLL_MAX) as i64;
            if at < start {
                -steps(start - at)
            } else if at >= end {
                steps(at - end)
            } else {
                0
            }
        };
        // The strip below the last full row still belongs to the text.
        let rows = outside(self.pointer.1, body.y, body.y + self.bars().0.length, ch);
        if self.wrap_owns_text() {
            // The page being prepared drives the next step when it arrives.
            let page = self.wrap_page().filter(|_| !self.wrap_waiting());
            let more = page.is_some_and(|page| if rows > 0 { !page.at_end } else { !page.at_start });
            return (if more { rows } else { 0 }, None);
        }
        let end = self.view.line_count().unwrap_or(0).saturating_sub(self.view.rows() as u64);
        let more = if rows > 0 { self.view.top() < end } else { self.view.top() > 0 };
        let left = body.x + self.text_start_px(cw);
        let columns = outside(self.pointer.0, left, left + self.columns() as usize * cw, cw);
        let start = match columns {
            ..=-1 if self.horizontal > 0 => Some(self.horizontal.saturating_sub(columns.unsigned_abs())),
            1.. => self.edge_right(columns.unsigned_abs() as usize),
            _ => None,
        };
        (if more { rows } else { 0 }, start)
    }

    /// Where the window starts `step` columns further right. `None` once the
    /// end of the line under the pointer is on screen; a rectangle goes on to
    /// the end of its longest line.
    fn edge_right(&self, step: usize) -> Option<u64> {
        let last = self.view.rows().saturating_sub(1);
        let row = (self.pointer.1.saturating_sub(self.body_area().y) / self.grid().1).min(last);
        // A rectangle covers the rows from its start, as far as they are on screen.
        let from = self.box_drag.map_or(row, |drag| {
            usize::try_from(drag.anchor.0.saturating_sub(self.view.top())).unwrap_or(last).min(last)
        });
        // The last column is for the caret behind the text.
        let columns = (self.columns() as usize).saturating_sub(1);
        let tab = usize::from(self.settings.editor.tab_size);
        (from.min(row)..=from.max(row)).find_map(|row| {
            let cells = text::cells(self.view.line(row)?, columns + step, tab);
            let hidden = cells.last().map_or(0, |cell| cell.column + cell.width).checked_sub(columns)?;
            let start = cells.iter().find(|cell| cell.column >= step.min(hidden).max(1))?;
            (hidden > 0).then(|| self.view.line_offset(row) + start.bytes.start as u64)
        })
    }

    /// One step per wake while the pointer stays outside, then no timer.
    pub(super) fn edge_scroll(&mut self, now: std::time::Instant) {
        if self.selecting && self.text_drag.moved && self.wrap_owns_text() {
            self.wrap_sync_live();
        }
        let (rows, start) = self.edge_step();
        if (rows, start) == (0, None) {
            self.edge_scroll_at = None;
            return;
        }
        if now < *self.edge_scroll_at.get_or_insert(now + EDGE_SCROLL) {
            return;
        }
        if self.wrap_owns_text() {
            self.edge_scroll_at = None;
            // The page that arrives next extends the selection.
            if !self.wrap_drag_scroll(rows) {
                self.text_drag.stuck = Some(self.pointer);
            } else if let Some(drag) = &mut self.box_drag {
                (drag.pointer, drag.step) = (Some(self.pointer), true);
            } else {
                let revision = self.view.editor().map(|editor| editor.document().revision());
                self.text_drag.follow = revision.map(|revision| (self.pointer, revision));
            }
            return;
        }
        self.edge_scroll_at = Some(now + EDGE_SCROLL);
        let before = (self.view.top(), self.horizontal);
        if rows != 0 {
            let damage = self.view.scroll(rows);
            self.apply(damage);
        }
        if let Some(start) = start {
            self.scroll_bar(false, start);
        }
        if self.box_drag.is_some() {
            self.box_extend();
        } else {
            self.place_caret(true);
        }
        if before == (self.view.top(), self.horizontal) {
            self.text_drag.stuck = Some(self.pointer);
            self.edge_scroll_at = None;
        }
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

    fn selection(app: &App) -> (u64, u64) {
        let cursor = app.view.editor().unwrap().primary_cursor();
        (cursor.anchor, cursor.head)
    }

    #[test]
    fn an_ordinary_drag_scrolls_at_every_edge_and_leaves_no_timer() {
        let line = "0123456789".repeat(12);
        let mut app = app(&vec![line.as_str(); 30].join("\n"), 5);
        let press = |app: &mut App, row, column| {
            at(app, row, column);
            app.text_drag = TextDrag::at(app.pointer);
            app.selecting = true;
            app.place_caret(false);
        };
        let mut now = Instant::now();
        let mut step = |app: &mut App| {
            app.edge_scroll(now);
            now += EDGE_SCROLL;
            app.edge_scroll(now);
        };
        press(&mut app, 1, 2);
        let start = selection(&app).0;
        step(&mut app);
        assert!(app.edge_scroll_at.is_none(), "a press inside the text runs no timer");
        at(&mut app, 7, 4);
        app.text_extend();
        step(&mut app);
        let (top, (anchor, head)) = (app.view.top(), selection(&app));
        assert!(top > 0 && anchor == start && head > start, "{top} {anchor}..{head}");
        assert_eq!(
            app.view.editor().unwrap().position_at(head).unwrap(),
            (top + 4, 4),
            "the last row under the pointer"
        );
        app.pointer.0 = app.body_area().x + app.body_area().width;
        app.text_extend();
        step(&mut app);
        assert!(app.horizontal > 0, "the right edge");
        app.pointer = (0, 0);
        app.text_extend();
        for _ in 0..200 {
            step(&mut app);
        }
        assert_eq!(
            (app.view.top(), app.horizontal, selection(&app)),
            (0, 0, (start, 0)),
            "back to the first character"
        );
        app.edge_scroll(now);
        assert!(app.edge_scroll_at.is_none(), "nothing left to scroll");
        at(&mut app, 7, 4);
        app.text_extend();
        app.edge_scroll(now);
        assert!(app.edge_scroll_at.is_some());
        app.selecting = false;
        app.edge_scroll(now);
        assert!(app.edge_scroll_at.is_none(), "releasing the button stops the timer");
    }

    /// Hold the pointer where it is until the timer stops: every horizontal offset on the way.
    fn hold(app: &mut App) -> Vec<u64> {
        let (mut now, mut seen) = (Instant::now(), vec![app.horizontal]);
        for _ in 0..400 {
            app.edge_scroll(now);
            if app.edge_scroll_at.is_none() {
                app.pending = Damage::default();
                app.edge_scroll(now + EDGE_SCROLL);
                assert_eq!((app.edge_scroll_at, &app.pending), (None, &Damage::default()), "nothing moves any more");
                return seen;
            }
            now += EDGE_SCROLL;
            seen.push(app.horizontal);
        }
        panic!("the timer never stops: {:?}", &seen[380..]);
    }
    /// Whether the end of the line on `row` is on screen, with room for the caret.
    fn shows_end(app: &App, row: usize) -> bool {
        let cells = text::cells(app.view.line(row).unwrap(), 4096, 4);
        cells.last().is_none_or(|cell| cell.column + cell.width < app.columns() as usize)
    }

    #[test]
    fn a_held_drag_scrolls_only_to_the_end_of_the_line_under_the_pointer() {
        let long = "0123456789".repeat(20);
        for line in ["short".to_owned(), long.clone(), "語x\t".repeat(60), "語".repeat(90)] {
            for alt in [false, true] {
                let mut app = app(&format!("{long}\n{line}\n{line}\n{long}"), 6);
                at(&mut app, 1, 2);
                if alt {
                    app.box_press();
                } else {
                    app.text_drag = TextDrag::at(app.pointer);
                    app.selecting = true;
                    app.place_caret(false);
                }
                let extend = if alt { App::box_extend } else { App::text_extend };
                let anchor = selection(&app).0;
                app.pointer = (app.body_area().x + app.body_area().width, app.pointer.1 + CH);
                extend(&mut app);
                let seen = hold(&mut app);
                assert!(seen.is_sorted(), "never backwards: {seen:?}");
                assert_eq!(app.horizontal > 0, line != "short", "Alt {alt}: {line} {seen:?}");
                assert!(shows_end(&app, 2), "Alt {alt}: {line}");
                if !alt {
                    let end = app.view.editor().unwrap().line_range(2).unwrap().end;
                    assert_eq!(selection(&app), (anchor, end));
                    app.pointer.0 = 0;
                    extend(&mut app);
                    let seen = hold(&mut app);
                    assert!(app.horizontal == 0 && seen.iter().rev().is_sorted(), "{seen:?}");
                }
            }
        }
        // A rectangle goes on to the end of its longest line.
        let mut app = app(&format!("short\n{long}\nshort\n{long}{long}"), 6);
        drag(&mut app, (0, 2), (2, 3));
        app.pointer.0 = app.body_area().x + app.body_area().width;
        app.box_extend();
        hold(&mut app);
        assert!(app.horizontal > 0 && shows_end(&app, 1) && !shows_end(&app, 3));
    }

    #[test]
    fn holding_the_button_beside_the_text_without_moving_does_not_scroll() {
        let mut app = app(&"0123456789".repeat(12), 3);
        app.scroll_bar(false, 50);
        at(&mut app, 0, 0);
        app.pointer.0 = app.body_area().x + 1;
        app.text_drag = TextDrag::at(app.pointer);
        app.selecting = true;
        app.place_caret(false);
        app.pointer.0 += 1;
        app.text_extend();
        app.edge_scroll(Instant::now());
        assert!(app.edge_scroll_at.is_none());
        assert_eq!(app.horizontal, 50);
    }

    #[test]
    fn a_trembling_alt_click_keeps_every_other_cursor() {
        let mut app = app(&"0123456789\n".repeat(8), 8);
        for row in 0..4 {
            at(&mut app, row, 2);
            app.box_press();
            app.selecting = false;
        }
        assert_eq!(heads(&app), [0, 2, 13, 24, 35]);
        at(&mut app, 5, 3);
        app.pointer.0 += CW - 2;
        app.box_press();
        let wanted = [0, 2, 13, 24, 35, 58];
        assert_eq!(heads(&app), wanted);
        // One pixel further is already the next column, but still a click.
        app.pointer.0 += 1;
        app.box_extend();
        app.edge_scroll(Instant::now());
        assert_eq!((heads(&app).as_slice(), app.edge_scroll_at), (&wanted[..], None));
        app.pointer.0 += 3 * CW;
        app.box_extend();
        assert_eq!(heads(&app).len(), 1, "a real drag selects a rectangle");
    }

    #[test]
    fn a_click_in_the_strip_below_the_last_row_never_scrolls() {
        for alt in [true, false] {
            let mut app = app(&"line\n".repeat(40), 6);
            app.size.1 += CH / 2;
            let body = app.body_area();
            app.pointer = (body.x + app.text_start_px(CW) + 1, body.y + 6 * CH + 3);
            if alt {
                app.box_press();
            } else {
                app.text_drag = TextDrag::at(app.pointer);
                app.selecting = true;
                app.place_caret(false);
            }
            let before = heads(&app);
            let now = Instant::now();
            for wait in 0..4 {
                app.edge_scroll(now + wait * EDGE_SCROLL);
            }
            assert_eq!((app.view.top(), heads(&app), app.edge_scroll_at), (0, before.clone(), None), "held still");
            app.pointer.0 += 2 * CW;
            if alt {
                app.box_extend()
            } else {
                app.text_extend()
            }
            app.edge_scroll(now);
            assert_eq!(app.edge_scroll_at, None, "moving along the strip stays inside the text");
        }
    }

    #[test]
    fn escape_command_keeps_the_main_cursor_and_its_selection() {
        for preset in [Preset::VsCode, Preset::NotepadPlusPlus, Preset::Vim] {
            let mut app = app("one\ntwo\nthree", 5);
            app.settings.keymap = preset;
            select(&mut app, 4, 7);
            assert!(!app.several_cursors());
            at(&mut app, 0, 1);
            app.box_press();
            app.selecting = false;
            assert!(app.several_cursors());
            app.edit(input::Action::Command("edit.singleCursor"));
            assert_eq!(
                (heads(&app), app.several_cursors()),
                (vec![1], false),
                "{preset:?}: the newest is the main one"
            );
        }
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
