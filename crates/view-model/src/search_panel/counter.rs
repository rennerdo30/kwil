//! What the search panel says about its result: "2 of 3,481" and its relatives.
use super::*;

/// Shown only when the engine really skipped lines (see `docs/SEARCH.md`).
pub(super) const LINE_LIMIT_NOTICE: &str = "Some very long lines were skipped, so there may be more matches.";
/// Replacing only the lines that were searched would look complete.
pub(super) const REPLACE_REFUSED: &str = "Nothing was replaced: some very long lines could not be searched.";

/// A finished scan of the current file. It stays valid while a rescan of the
/// same text and query runs, because the selection has not moved yet.
pub(super) struct Settled {
    /// The document and revision that were scanned.
    pub source: Option<(SessionDocumentId, u64)>,
    pub total: u64,
    /// The match the scan was asked about and its zero-based index.
    pub current: Option<(Match, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counter {
    /// No query, or no result to describe.
    Empty,
    Counting(u64),
    Total(u64),
    /// One-based index of the selected match.
    Position {
        index: u64,
        total: u64,
    },
}

impl Counter {
    pub fn label(self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::Counting(0) => "Searching…".into(),
            Self::Counting(count) => format!("≈ {}", counted(count, "match", "matches")),
            Self::Total(0) => "No results".into(),
            Self::Total(total) => counted(total, "match", "matches"),
            Self::Position { index, total } => format!("{} of {}", grouped(index), grouped(total)),
        }
    }
}

/// "5 results in 2 files", with the honest variant for each unfinished state.
pub(super) fn folder_label(state: &SearchState) -> String {
    let complete = state.status == SearchStatus::Complete;
    if state.count == 0 {
        return if complete { "No results" } else { "Searching…" }.into();
    }
    let results = counted(state.count, "result", "results");
    let label = match &state.tree {
        Some(tree) if tree.truncated() => {
            format!("{results}, showing the first {}", grouped(crate::search_results::MAX_RESULTS as u64))
        }
        Some(tree) => format!("{results} in {}", counted(tree.matching_files(), "file", "files")),
        None => results,
    };
    if complete { label } else { format!("≈ {label}") }
}

impl SearchPanel {
    /// The match under the primary selection, when its position is known.
    pub fn current_match(&self, view: &Workspace) -> Option<Match> {
        self.position(view).map(|(hit, _)| hit)
    }
    /// The primary selection is exactly one of the highlighted matches.
    pub fn match_selected(&self, view: &Workspace) -> bool {
        let Some((document, revision)) = Self::active(view) else { return false };
        let Some(selection) = view.editor().map(|editor| editor.primary_cursor().selection()) else { return false };
        let hits = self.visible_hits(document, revision);
        !selection.is_empty()
            && hits[hits.partition_point(|hit| hit.offset < selection.start)..]
                .first()
                .is_some_and(|hit| hit.offset == selection.start && hit.offset + hit.len == selection.end)
    }
    /// Another query, option, document or revision has other numbers.
    pub(super) fn forget_count(&mut self) {
        self.settled = None;
        self.counting = 0;
        self.limited = false;
        self.marked = None;
    }
    fn settled(&self, view: &Workspace) -> Option<&Settled> {
        self.settled.as_ref().filter(|settled| settled.source == Self::active(view))
    }
    fn position(&self, view: &Workspace) -> Option<(Match, u64)> {
        let settled = self.settled(view).filter(|_| self.mode != SearchMode::Files)?;
        let selection = view.editor()?.primary_cursor().selection();
        let selected = |hit: &Match| selection == (hit.offset..hit.offset + hit.len);
        if let Some(current) = settled.current.filter(|(hit, _)| selected(hit)) {
            return Some(current);
        }
        // Another match, selected by hand: the first page knows its place.
        let (document, revision) = Self::active(view)?;
        let hits = self.visible_hits(document, revision);
        let page = &hits[..self.page_hits.min(hits.len())];
        let at = page.partition_point(|hit| hit.offset < selection.start);
        page.get(at).filter(|hit| !selection.is_empty() && selected(hit)).map(|hit| (*hit, at as u64))
    }
    pub fn counter(&self, view: &Workspace) -> Counter {
        match self.settled(view) {
            _ if self.query.text.is_empty() => Counter::Empty,
            Some(settled) => match self.position(view) {
                Some((_, index)) => Counter::Position { index: index + 1, total: settled.total },
                None => Counter::Total(settled.total),
            },
            None if self.pending => Counter::Counting(self.counting),
            None => Counter::Empty,
        }
    }
    /// What the panel has to say besides the counter: an error, a finished
    /// replacement or a limit the engine hit. The bool marks errors.
    pub fn message(&self) -> Option<(&str, bool)> {
        if let Some(error) = &self.error {
            return Some((error, true));
        }
        if self.replacement_pending.is_some() {
            return Some((&self.status, false));
        }
        match &self.replacement_notice {
            Some((epoch, notice)) if *epoch == self.epoch => Some((notice, false)),
            _ => self.limited.then_some((LINE_LIMIT_NOTICE, false)),
        }
    }
    /// The one-line form for a status bar or a terminal card. The count comes
    /// first, so that a narrow line cuts the explanation.
    pub(super) fn describe(&self, view: &Workspace) -> String {
        let label = self.counter(view).label();
        match self.message() {
            Some((message, false)) if label.is_empty() => message.to_owned(),
            Some((message, false)) => format!("{label} · {message}"),
            _ => label,
        }
    }
    /// The caret moved onto or off the match that the counter names.
    pub(super) fn sync_position(&mut self, view: &Workspace) -> SearchOutcome {
        let marked = self.current_match(view);
        if std::mem::replace(&mut self.marked, marked) == marked || self.replacement_pending.is_some() {
            return SearchOutcome::default();
        }
        self.status = self.describe(view);
        // With a closed panel only a jump is news for the status bar.
        SearchOutcome {
            damage: SearchDamage {
                panel: self.open,
                status: self.open || marked.is_some(),
                hit_rows: self.hit_rows(view),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}
