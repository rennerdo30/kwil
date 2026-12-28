//! Moving, folding and opening rows of the grouped folder result list. Only a
//! session with a `ResultTree` takes this path; the terminal pages results.
use super::*;
use crate::search_results::{ResultRow, ResultTree};

impl SearchPanel {
    /// The keyboard acts on the result list instead of a field.
    pub fn list_focused(&self) -> bool {
        self.list_focus
    }
    /// Rows one Page Up or Page Down moves, as last painted.
    pub fn set_page_rows(&mut self, rows: usize) {
        self.page_rows = rows.max(1);
    }
    /// The list the panel shows; a replacement preview has its own pages.
    pub fn tree<'a>(&self, session: &'a SearchSession) -> Option<&'a ResultTree> {
        session.state().tree.as_ref().filter(|_| self.shows_tree())
    }
    fn shows_tree(&self) -> bool {
        self.mode == SearchMode::Files
            && !self.folder_preview()
            && !self.folder.previewing
            && !self.folder.reports_failures
    }
    pub(super) fn tree_input(
        &mut self,
        session: &mut SearchSession,
        input: SearchInput<'_>,
    ) -> Option<Result<SearchOutcome, String>> {
        if !self.shows_tree() {
            return None;
        }
        // A list from before the last edit is still visible, but inert.
        let current = self.request_key.is_some() && self.request_key == session.key();
        let tree = session.tree_mut()?;
        let current = current && tree.key() == self.request_key;
        let page = self.page_rows as isize;
        let mut open = None;
        let mut focus_text = false;
        match input {
            // Down enters the list from a field; Up on its first row leaves it.
            SearchInput::RowPrevious if self.list_focus => match tree.selected() {
                Some(row) if tree.index_of(row) > 0 => tree.step(-1),
                _ => self.list_focus = false,
            },
            SearchInput::RowPrevious => {}
            SearchInput::RowNext | SearchInput::PageNext | SearchInput::PagePrevious => {
                tree.step(match input {
                    SearchInput::RowNext => 1,
                    SearchInput::PageNext => page,
                    _ => -page,
                });
                self.list_focus = !tree.is_empty();
            }
            SearchInput::Home if self.list_focus => tree.step(isize::MIN),
            SearchInput::End if self.list_focus => tree.step(isize::MAX),
            SearchInput::Left if self.list_focus => tree.fold_selected(true),
            SearchInput::Right if self.list_focus => tree.fold_selected(false),
            SearchInput::Next | SearchInput::NextResult => open = tree.step_line(true),
            SearchInput::Previous | SearchInput::PreviousResult => open = tree.step_line(false),
            // A click can arrive for a row that a newer list no longer has.
            SearchInput::Result(row) if tree.select(row) => {
                self.list_focus = true;
                match row {
                    ResultRow::File(file) => tree.toggle(file),
                    ResultRow::Line { .. } => open = Some(row),
                }
            }
            SearchInput::Result(_) => {}
            SearchInput::OpenResult => {
                match tree.selected() {
                    Some(ResultRow::File(file)) => tree.toggle(file),
                    Some(row) => open = Some(row),
                    None => open = tree.step_line(true),
                }
                focus_text = open.is_some();
            }
            _ => return None,
        }
        self.error = None;
        let action = open.filter(|_| current).and_then(|row| {
            let (path, range, line_number) = tree.target(row)?;
            let found = tree.found(row);
            Some(SearchAction::OpenFile { key: tree.key()?, path: path.to_owned(), range, line_number, found })
        });
        Some(Ok(SearchOutcome { focus_text: focus_text && action.is_some(), action, ..SearchOutcome::panel() }))
    }
    /// Tab reaches the list after the last field, if it has rows.
    pub(super) fn step_field(&mut self, session: Option<&mut SearchSession>, forward: bool) {
        let fields = self.visible_fields();
        let mut tree = session.and_then(SearchSession::tree_mut).filter(|tree| self.shows_tree() && !tree.is_empty());
        let stops = fields.len() + usize::from(tree.is_some());
        let at = if self.list_focus {
            fields.len()
        } else {
            fields.iter().position(|field| *field == self.field).unwrap_or(0)
        };
        let next = (at + if forward { 1 } else { stops - 1 }) % stops;
        self.list_focus = next == fields.len();
        match &mut tree {
            Some(tree) if self.list_focus && tree.selected().is_none() => tree.step(1),
            _ if !self.list_focus => self.field = fields[next],
            _ => {}
        }
    }
    /// Show or hide the replacement field for the next folder search.
    pub fn set_replacing(&mut self, replacing: bool) {
        self.replacing = replacing;
    }
    pub(super) fn toggle_replace(&mut self) {
        match self.mode {
            SearchMode::Find => self.mode = SearchMode::Replace,
            SearchMode::Replace => self.mode = SearchMode::Find,
            SearchMode::Files => {
                self.replacing = !self.replacing;
                if self.folder_preview() || self.folder.previewing {
                    self.folder.reset();
                    self.refresh_needed = true;
                }
            }
        }
        if !self.visible_fields().contains(&self.field) {
            self.field = SearchField::Query;
        }
    }
}
