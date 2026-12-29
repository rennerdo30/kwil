//! Terminal adapter for the shared search worker and interaction model.
//! Only cached viewport cells and bounded panel metadata are read on draw.
use super::*;
use kwil_view_model::search_panel::{SearchField, SearchInput, SearchMode, SearchOutcome, SearchPanel};
use kwil_view_model::search_session::{SearchAction, SearchSession, SelectionMode};
use std::time::Duration;

#[derive(Default)]
pub(super) struct SearchHost {
    session: Option<SearchSession>,
    panel: SearchPanel,
    origin: Option<Origin>,
    painted: Option<Painted>,
    body_gate: Option<kwil_view_model::wrap_session::MutationGate>,
    body_closed: bool,
    replacement: Option<(kwil_view_model::search_session::SearchKey, u64)>,
    closing_request: Option<Box<kwil_view_model::search_session::SearchRequest>>,
}

/// A cursor-only change must invalidate an asynchronous navigation too.
struct Origin {
    document: kwil_view_model::SessionDocumentId,
    epoch: u64,
    editor: Option<EditorOrigin>,
}
struct EditorOrigin {
    revision: u64,
    sequence: u64,
    cursors: Vec<kwil_view_model::Cursor>,
    primary: usize,
}
impl Origin {
    fn capture(view: &Workspace) -> Self {
        Self {
            document: view.active_id(),
            epoch: view.input_epoch(),
            editor: view.editor().map(|editor| EditorOrigin {
                revision: editor.document().revision(),
                sequence: editor.next_edit_sequence(),
                cursors: editor.cursors().to_vec(),
                primary: editor.primary_index(),
            }),
        }
    }
    fn matches(&self, view: &Workspace) -> bool {
        self.document == view.active_id()
            && self.epoch == view.input_epoch()
            && match (&self.editor, view.editor()) {
                (None, None) => true,
                (Some(origin), Some(editor)) => {
                    origin.revision == editor.document().revision()
                        && origin.sequence == editor.next_edit_sequence()
                        && origin.cursors == editor.cursors()
                        && origin.primary == editor.primary_index()
                }
                _ => false,
            }
    }
}

/// One bounded painted card. A click consumes the native action captured for
/// those exact cells, never an index into a newer worker page or layout.
struct Painted {
    bounds: Rect,
    area: Rect,
    epoch: u64,
    origin: Origin,
    fields: Vec<(Rect, SearchField)>,
    rows: Vec<(Rect, SearchAction)>,
}

impl SearchHost {
    pub(super) fn body_gate(&mut self, gate: kwil_view_model::wrap_session::MutationGate, closed: bool) {
        self.body_gate = Some(gate);
        self.body_closed = closed;
    }
    fn body_refused(&mut self, view: &mut Workspace) -> bool {
        let message = if self.body_closed {
            Some("Wrapped body is settling; document input was not applied")
        } else {
            self.body_gate.and_then(wrap_ui::mutation_notice)
        };
        if let Some(message) = message {
            self.notice(view, message.into());
            true
        } else {
            false
        }
    }
    pub(super) fn start(
        &mut self,
        view: &mut Workspace,
        keys: &mut KeymapEngine,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        match SearchSession::new(wake) {
            Ok(session) => {
                self.session = Some(session);
                self.sync(view, keys);
            }
            Err(error) => self.notice(view, format!("Find unavailable: {error}; query input is retained")),
        }
    }
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_open()
    }
    pub(super) fn files_mode(&self) -> bool {
        self.panel.mode() == SearchMode::Files
    }
    /// Supplied by the existing worker's PaletteRoot event. Never resolve a
    /// directory or reconstruct a native path from its display on this thread.
    pub(super) fn root_ready(
        &mut self,
        view: &mut Workspace,
        keys: &mut KeymapEngine,
        root: std::path::PathBuf,
    ) -> bool {
        let result = match &mut self.session {
            Some(session) => self.panel.root_ready(session, view, root),
            None => self.panel.set_root(root).map(|_| SearchOutcome::default()),
        };
        match result {
            Ok(outcome) => self.outcome(view, keys, outcome),
            Err(error) => {
                self.notice(view, error);
                true
            }
        }
    }
    fn notice(&mut self, view: &mut Workspace, error: String) {
        self.panel.set_error(error.clone());
        view.set_notice(error);
    }
    fn outcome(&mut self, view: &mut Workspace, keys: &mut KeymapEngine, mut outcome: SearchOutcome) -> bool {
        let changed = outcome.damage.panel
            || outcome.damage.status
            || outcome.damage.signal
            || !outcome.damage.hit_rows.is_empty()
            || outcome.damage.restore_editor
            || outcome.action.is_some();
        if outcome.damage.status {
            // The open card shows its own state; the status line repeats none.
            let shown = outcome.damage.restore_editor || self.panel.is_open();
            view.set_notice(if shown { String::new() } else { self.panel.status().into() });
        }
        outcome.restore_context(keys);
        if let Some(action) = outcome.action.take() {
            self.action(view, keys, action);
        }
        changed
    }
    pub(super) fn command(
        &mut self,
        view: &mut Workspace,
        keys: &mut KeymapEngine,
        settings: &Settings,
        call: kwil_core_commands::vim::Invocation,
    ) -> bool {
        if view.file_prompt().is_some() {
            self.notice(view, "Finish or cancel the current file prompt before Find".into());
            return true;
        }
        if call.id == "search.substitute" {
            self.notice(view, "Vim substitution arguments are not attached; use Replace".into());
            return true;
        }
        self.origin = Some(Origin::capture(view));
        let result = match &mut self.session {
            Some(session) => self.panel.command(session, view, call.id, &settings.search),
            None => self
                .panel
                .open(
                    match call.id {
                        "search.replace" => SearchMode::Replace,
                        "search.findInFiles" | "search.replaceInFiles" | "search.setInclude" | "search.setExclude" => {
                            SearchMode::Files
                        }
                        _ => SearchMode::Find,
                    },
                    &settings.search,
                )
                .map(Some),
        };
        match result {
            Ok(Some(outcome)) => {
                self.panel.enter_context(keys);
                self.outcome(view, keys, outcome);
            }
            Ok(None) => self.notice(view, format!("Search command is not attached: {}", call.id)),
            Err(error) => {
                self.panel.enter_context(keys);
                self.notice(view, error);
            }
        }
        if self.session.is_none() {
            if let Some(field) = match call.id {
                "search.setInclude" => Some(SearchField::Include),
                "search.setExclude" => Some(SearchField::Exclude),
                _ => None,
            } {
                self.input(view, keys, SearchInput::Focus(field));
            }
            if call.id == "search.replaceInFiles" {
                self.notice(view, "Search worker is starting; replacement input is retained".into());
            }
        }
        if call.id == "search.find"
            && let kwil_core_commands::vim::Argument::Search(query) = &call.argument
        {
            self.input(view, keys, SearchInput::SelectAll);
            self.input(view, keys, SearchInput::Text(query));
            self.input(view, keys, SearchInput::Next);
        }
        true
    }
    pub(super) fn input(&mut self, view: &mut Workspace, keys: &mut KeymapEngine, input: SearchInput<'_>) -> bool {
        if matches!(input, SearchInput::ReplaceNext | SearchInput::ReplaceAll) && self.body_refused(view) {
            return true;
        }
        self.origin = Some(Origin::capture(view));
        let result = match &mut self.session {
            Some(session) => self.panel.input(session, view, input),
            None => self.panel.deferred_input(input),
        };
        match result {
            Ok(outcome) => self.outcome(view, keys, outcome),
            Err(error) => {
                self.notice(view, error);
                true
            }
        }
    }
    pub(super) fn close(&mut self, view: &mut Workspace, keys: &mut KeymapEngine) {
        if self.is_open() {
            self.input(view, keys, SearchInput::Cancel);
        }
    }
    pub(super) fn ready(&mut self, view: &mut Workspace, keys: &mut KeymapEngine) -> bool {
        let Some(session) = &mut self.session else { return false };
        let outcome = self.panel.worker_ready(session, view);
        self.outcome(view, keys, outcome)
    }
    pub(super) fn sync(&mut self, view: &mut Workspace, keys: &mut KeymapEngine) -> bool {
        let Some(session) = &mut self.session else { return false };
        match self.panel.sync_document(session, view) {
            Ok(outcome) => self.outcome(view, keys, outcome),
            Err(error) => {
                self.notice(view, error);
                true
            }
        }
    }
    pub(super) fn settings(&mut self, view: &mut Workspace, keys: &mut KeymapEngine, settings: &Settings) {
        let previous_epoch = self.panel.epoch();
        let result = match &mut self.session {
            Some(session) => self.panel.settings_ready(session, view, &settings.search),
            None => self.panel.sync_settings(&settings.search).map(|_| SearchOutcome::default()),
        };
        // An unrelated reload cannot bless navigation issued before the
        // cursor moved. Changed policy invalidates that old followup in the
        // shared panel before a new origin is captured here.
        if self.panel.epoch() != previous_epoch {
            self.origin = Some(Origin::capture(view));
        }
        match result {
            Ok(outcome) => {
                self.outcome(view, keys, outcome);
            }
            Err(error) => self.notice(view, error),
        }
        self.panel.enter_context(keys);
    }
    fn action(&mut self, view: &mut Workspace, keys: &mut KeymapEngine, action: SearchAction) {
        if matches!(action, SearchAction::FolderClosed { .. })
            && self.session.as_ref().is_none_or(|session| !self.panel.validate_action(session, view, &action))
        {
            self.panel.folder_failed("Folder action changed before admission".into());
            return;
        }
        if let SearchAction::FolderClosed { key, index, offset, plan, cancel } = action {
            if let Err(error) = view.submit_folder_closed(key.generation, index, offset, plan, cancel) {
                self.panel.folder_failed(error.to_string());
                self.notice(view, self.panel.status().to_owned());
            }
            return;
        }
        let folder_action = self.panel.folder_replacement_action(&action);
        if !matches!(&action, SearchAction::OpenFile { .. }) && self.body_refused(view) {
            if folder_action {
                self.panel.folder_failed("Folder replacement stopped while wrapping settles; preview again".into());
            }
            return;
        }
        let Some(session) = &mut self.session else { return };
        if !self.panel.validate_action(session, view, &action)
            || (!self.panel.folder_replacement_action(&action)
                && self.origin.as_ref().is_none_or(|origin| !origin.matches(view)))
        {
            if folder_action {
                self.panel.folder_failed("Folder replacement target changed; preview again".into());
                self.notice(view, self.panel.status().to_owned());
            } else {
                self.notice(view, "Search navigation cancelled: its document, query or cursor changed".into());
            }
            return;
        }
        if let SearchAction::OpenFile { path, line_number, found, .. } = action {
            // Search ranges address ORIGINAL bytes (UTF-16 included). The
            // document worker's CLI navigation resolves decoded logical lines.
            if !path.is_absolute() || line_number == 0 {
                self.notice(view, "Folder result has an invalid native path or line".into());
                return;
            }
            self.origin = None;
            match view.open_search_result(path, line_number, found.as_ref()) {
                Ok(true) => {}
                Ok(false) => self.notice(view, "This line has changed since the search".into()),
                Err(error) => self.notice(view, format!("Folder result could not open: {error}")),
            }
            self.panel.enter_context(keys);
            return;
        }
        if matches!(&action, SearchAction::Replace(_)) {
            let acknowledgement = match self.panel.replacement_acknowledgement(session, view, &action) {
                Ok(acknowledgement) => acknowledgement,
                Err(error) => {
                    self.notice(view, error);
                    return;
                }
            };
            let SearchAction::Replace(recipe) = action else { unreachable!() };
            let key = recipe.key;
            match view.submit_search_replacement(recipe) {
                Ok(()) => {
                    // ROOT supplies this scalar-only accessor over the exact
                    // accepted loan; the editor remains solely model-owned.
                    self.replacement = view.search_replacement_operation(key).map(|operation| (key, operation));
                    let outcome = self.panel.replacement_admitted(session, acknowledgement);
                    self.origin = None;
                    self.outcome(view, keys, outcome);
                }
                Err(error) => {
                    if folder_action {
                        self.panel.folder_failed(error.to_string());
                        self.notice(view, self.panel.status().to_owned());
                    } else {
                        self.notice(view, format!("Replacement was not admitted: {error}"));
                    }
                }
            }
            return;
        }
        let result = match &action {
            SearchAction::Select { range, mode, .. } => {
                let editor = view.editor_mut().expect("validated editor");
                let mut cursors =
                    if *mode == SelectionMode::AddCursor { editor.cursors().to_vec() } else { Vec::new() };
                cursors.push(kwil_view_model::Cursor { anchor: range.start, head: range.end, desired_column: None });
                let primary = cursors.len() - 1;
                editor.set_cursors(cursors, primary)
            }
            SearchAction::SeedSelections { cursors, primary, from_selection, .. } => {
                if *from_selection {
                    Ok(Default::default())
                } else {
                    view.editor_mut().expect("validated editor").set_cursors(
                        cursors
                            .iter()
                            .map(|cursor| kwil_view_model::Cursor {
                                anchor: cursor.anchor,
                                head: cursor.head,
                                desired_column: None,
                            })
                            .collect(),
                        *primary,
                    )
                }
            }
            SearchAction::OpenFile { .. } => unreachable!("native file action handled above"),
            SearchAction::Replace(_) | SearchAction::FolderClosed { .. } => unreachable!(),
        };
        match result {
            Ok(damage) => {
                view.refresh_after_edit(damage);
                let result = self.panel.action_applied(session, view, &action);
                self.origin = Some(Origin::capture(view));
                match result {
                    Ok(outcome) => {
                        self.outcome(view, keys, outcome);
                    }
                    Err(error) => self.notice(view, error),
                }
            }
            Err(error) => self.notice(view, error.to_string()),
        }
    }
    /// Sealed receive has already restored the original editor. Match the
    /// scalar key AND operation before normal interactive search follow-up.
    pub(super) fn document_update(
        &mut self,
        view: &mut Workspace,
        keys: &mut KeymapEngine,
        update: &kwil_view_model::workspace_document::WorkspaceDocumentUpdate,
        info: Option<kwil_view_model::workspace_document::ResultInfo>,
        interactive: bool,
    ) -> Result<(), String> {
        if let Some(receipt) = update.replacement {
            // The slot can become occupied between scalar inspection and
            // receive. The original admitted (key, operation) is authoritative;
            // an empty earlier inspection must not reject a newly ready loan.
            if !info.is_none_or(|info| {
                info.kind == kwil_view_model::workspace_document::ResultKind::Replaced
                    && info.document == Some(kwil_view_model::SessionDocumentId(receipt.key.document_id))
                    && info.operation == Some(receipt.operation)
            }) || self.replacement != Some((receipt.key, receipt.operation))
            {
                return Err("Replacement receipt does not match the admitted search loan".into());
            }
        }
        if !interactive {
            if let Some(receipt) = update.replacement {
                self.acknowledge_shutdown_replacement(receipt)?;
            }
            return Ok(());
        }
        if let Some(receipt) = update.replacement
            && let Some(session) = &mut self.session
        {
            let result = if receipt.succeeded { Ok(()) } else { Err(view.notice().to_owned()) };
            let outcome = self.panel.replacement_finished(session, view, receipt.key, result);
            self.replacement = None;
            self.origin = Some(Origin::capture(view));
            match outcome {
                Ok(outcome) => {
                    self.outcome(view, keys, outcome);
                }
                Err(error) => self.notice(view, error),
            }
        }
        // A receipt can unblock a retained replacement recipe even when the
        // search worker has no further results (and therefore no further wake).
        self.ready(view, keys);
        Ok(())
    }
    /// No sync, worker_ready, cancellation, fresh snapshot or new search while
    /// the original Workspace is sealed inside its shutdown bundle.
    pub(super) fn acknowledge_shutdown_replacement(
        &mut self,
        receipt: kwil_view_model::workspace_document::ExactReplacementReceipt,
    ) -> Result<(), String> {
        if self.replacement != Some((receipt.key, receipt.operation)) {
            return Err("Shutdown replacement receipt does not match the admitted search loan".into());
        }
        self.replacement = None;
        Ok(())
    }
    pub(super) fn shutdown_replacement_matches(
        &self,
        receipt: kwil_view_model::workspace_document::ExactReplacementReceipt,
    ) -> bool {
        self.replacement == Some((receipt.key, receipt.operation))
    }
    pub(super) fn source_release_binding(&self) -> kwil_view_model::workspace_document::DocumentSearchBinding {
        use kwil_view_model::workspace_document::DocumentSearchBinding;
        self.session
            .as_ref()
            .and_then(SearchSession::source_release_key)
            .map_or(DocumentSearchBinding::NoSearchWorker, DocumentSearchBinding::SearchWorker)
    }
    /// Transfer both existing request owners to their actual search worker.
    /// A refusal stays in this same retained facade, never in a new executor.
    pub(super) fn take_shutdown_worker(
        &mut self,
    ) -> Result<Option<kwil_view_model::search_session::SearchWorker>, String> {
        let Some(session) = &mut self.session else {
            return if self.closing_request.is_none() {
                Ok(None)
            } else {
                Err("Search closing request has no worker".into())
            };
        };
        let result = if let Some(request) = self.closing_request.take() {
            session.take_shutdown_with(Some(*request))
        } else {
            self.panel.take_shutdown(session)
        };
        match result {
            Ok(worker) => Ok(Some(worker)),
            Err(request) => {
                self.closing_request = request;
                Err("Search close refused; exact session and request retained".into())
            }
        }
    }
    #[cfg(test)]
    fn shutdown(mut self, deadline: std::time::Instant) -> std::io::Result<()> {
        match self.take_shutdown_worker().map_err(std::io::Error::other)? {
            None => Ok(()),
            Some(worker) => match test_support::finish_search_worker_off_ui(worker, deadline) {
                ControlFlow::Continue(()) => Ok(()),
                ControlFlow::Break(error) => Err(std::io::Error::other(error)),
            },
        }
    }
}

/// Search commands from both editor keys and palette actions meet here.
pub(super) fn resolve(
    host: &mut SearchHost,
    view: &mut Workspace,
    keys: &mut KeymapEngine,
    settings: &Settings,
    intent: KeyResult,
) -> KeyResult {
    match intent {
        KeyResult::Search(call) => KeyResult::Changed(host.command(view, keys, settings, call)),
        intent => {
            if !matches!(intent, KeyResult::Changed(_)) {
                host.close(view, keys);
            }
            intent
        }
    }
}

pub(super) fn key(
    host: &mut SearchHost,
    view: &mut Workspace,
    event: KeyEvent,
    keys: &mut KeymapEngine,
    settings: &Settings,
    elapsed: Duration,
) -> KeyResult {
    if !host.is_open() {
        return super::key(view, event, elapsed, keys, settings.keymap);
    }
    keys.set_context(kwil_core_commands::Context::Palette);
    if let Some(chord) = chord(event) {
        match keys.feed(chord) {
            VimResult::Pending => return KeyResult::Changed(false),
            VimResult::Error(error) => {
                host.notice(view, error);
                return KeyResult::Changed(true);
            }
            VimResult::Unbound if keys.suppresses_fallback() => return KeyResult::Changed(false),
            VimResult::Command(call) => {
                let input = match call.id {
                    "palette.cancel" => Some(SearchInput::Cancel),
                    "palette.accept" => Some(enter(&host.panel, event)),
                    "palette.next" if host.files_mode() => Some(SearchInput::RowNext),
                    "palette.previous" if host.files_mode() => Some(SearchInput::RowPrevious),
                    "motion.pageDown" if host.files_mode() => Some(SearchInput::PageNext),
                    "motion.pageUp" if host.files_mode() => Some(SearchInput::PagePrevious),
                    "palette.next" | "search.findNext" => Some(SearchInput::Next),
                    "palette.previous" | "search.findPrevious" => Some(SearchInput::Previous),
                    "edit.selectAll" => Some(SearchInput::SelectAll),
                    "edit.backspace" => Some(SearchInput::Backspace),
                    "edit.delete" => Some(SearchInput::Delete),
                    "motion.left" => Some(SearchInput::Left),
                    "motion.right" => Some(SearchInput::Right),
                    "motion.lineStart" | "motion.smartHome" => Some(SearchInput::Home),
                    "motion.lineEnd" => Some(SearchInput::End),
                    _ => None,
                };
                if let Some(input) = input {
                    return KeyResult::Changed(host.input(view, keys, input));
                }
                if !is_search(call.id) {
                    if call.id.starts_with("edit.") || call.id.starts_with("motion.") {
                        host.notice(view, "This editor shortcut is unavailable in the search field".into());
                        return KeyResult::Changed(true);
                    }
                    host.close(view, keys);
                }
                return invoke(view, call, false, elapsed, settings.keymap);
            }
            VimResult::Unbound => {}
        }
    }
    let ctrl = event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
    let input = match event.code {
        KeyCode::Esc => SearchInput::Cancel,
        KeyCode::Tab if event.modifiers.contains(KeyModifiers::SHIFT) => SearchInput::PreviousField,
        KeyCode::BackTab => SearchInput::PreviousField,
        KeyCode::Tab => SearchInput::NextField,
        KeyCode::Enter => enter(&host.panel, event),
        KeyCode::F(3) if event.modifiers.contains(KeyModifiers::SHIFT) => SearchInput::Previous,
        KeyCode::Down if host.files_mode() => SearchInput::RowNext,
        KeyCode::Up if host.files_mode() => SearchInput::RowPrevious,
        KeyCode::PageDown if host.files_mode() => SearchInput::PageNext,
        KeyCode::PageUp if host.files_mode() => SearchInput::PagePrevious,
        KeyCode::F(3) | KeyCode::Down => SearchInput::Next,
        KeyCode::Up => SearchInput::Previous,
        KeyCode::Left => SearchInput::Left,
        KeyCode::Right => SearchInput::Right,
        KeyCode::Home => SearchInput::Home,
        KeyCode::End => SearchInput::End,
        KeyCode::Backspace => SearchInput::Backspace,
        KeyCode::Delete => SearchInput::Delete,
        KeyCode::Char(c) if !ctrl && event.modifiers.contains(KeyModifiers::ALT) => match c.to_ascii_lowercase() {
            'r' => SearchInput::ToggleRegex,
            'c' => SearchInput::ToggleCase,
            'w' => SearchInput::ToggleWord,
            's' => SearchInput::ToggleSelection,
            _ => return KeyResult::Changed(false),
        },
        KeyCode::Char('a' | 'A') if ctrl => SearchInput::SelectAll,
        KeyCode::Char('d' | 'D') if ctrl => SearchInput::AddCursor,
        KeyCode::Char(c) if !ctrl && !event.modifiers.contains(KeyModifiers::ALT) && !c.is_control() => {
            return KeyResult::Changed(host.input(view, keys, SearchInput::Text(&c.to_string())));
        }
        _ => return KeyResult::Changed(false),
    };
    KeyResult::Changed(host.input(view, keys, input))
}
fn enter(panel: &SearchPanel, event: KeyEvent) -> SearchInput<'static> {
    let shift = event.modifiers.contains(KeyModifiers::SHIFT);
    if event.modifiers.contains(KeyModifiers::ALT) && panel.folder_preview() {
        return SearchInput::FolderDetails;
    }
    if panel.mode() == SearchMode::Files {
        if event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) {
            if shift { SearchInput::ReplaceAll } else { SearchInput::ReplaceNext }
        } else {
            SearchInput::SelectRow(panel.selected())
        }
    } else if event.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        && panel.mode() == SearchMode::Replace
    {
        if shift { SearchInput::ReplaceAll } else { SearchInput::ReplaceNext }
    } else if shift {
        SearchInput::Previous
    } else {
        SearchInput::Next
    }
}
pub(super) fn is_search(command: &str) -> bool {
    command.starts_with("search.") || command == "edit.selectNextMatch"
}

fn card(area: Rect, panel: &SearchPanel) -> Option<Rect> {
    let width = area.width.min(90);
    let height = if panel.mode() == SearchMode::Files {
        (panel.visible_fields().len() as u16 + 15).min(area.height)
    } else {
        (panel.visible_fields().len() as u16 + 4).min(area.height.saturating_sub(1))
    };
    (width != 0 && height != 0).then_some(Rect { x: area.x + area.width - width, y: area.y, width, height })
}

/// Field and result windows depend only on bounded metadata. Tiny terminals
/// keep the focused field and cancel hint; clicks never leak into the body.
fn visible_fields(panel: &SearchPanel, area: Rect) -> &[SearchField] {
    let fields = panel.visible_fields();
    if area.height < fields.len() as u16 + 4 || area.width < 24 {
        let index = fields.iter().position(|field| *field == panel.field()).unwrap_or(0);
        &fields[index..index + 1]
    } else {
        fields
    }
}
fn result_window(panel: &SearchPanel, area: Rect) -> (usize, u16, usize) {
    let first_y = visible_fields(panel, area).len() as u16 + 2;
    let rows = area.height.saturating_sub(first_y + 1) as usize;
    let first = panel.selected().saturating_add(1).saturating_sub(rows);
    (first, first_y, rows)
}
fn field_label(field: SearchField) -> &'static str {
    match field {
        SearchField::Query => "Find",
        SearchField::Replacement => "With",
        SearchField::Root => "Root",
        SearchField::Include => "Include",
        SearchField::Exclude => "Exclude",
    }
}
fn window(text: &str, cursor: usize, columns: usize) -> (String, usize) {
    let start =
        text[..cursor].char_indices().rev().take(columns.saturating_sub(1) / 2).last().map_or(cursor, |(at, _)| at);
    let cells = kwil_view_model::grid::cells(&text.as_bytes()[start..], columns, 4);
    let caret = cells.iter().take_while(|cell| cell.bytes.start < cursor - start).map(|cell| cell.width).sum();
    let label =
        cells.into_iter().map(|cell| if cell.text == "\t" { " ".repeat(cell.width) } else { cell.text }).collect();
    (label, caret)
}
#[cfg(test)]
pub(super) fn draw(
    frame: &mut ratatui::Frame,
    host: &mut SearchHost,
    view: &Workspace,
    layout: kwil_core_commands::settings::TabLayout,
) {
    draw_prepared(frame, host, view, layout, None, false);
}
fn paint_prepared_hits(frame: &mut ratatui::Frame, host: &SearchHost, wrap: &wrap_ui::Host) {
    if let Some(key) = wrap.key() {
        let hits =
            host.panel.visible_hits(kwil_view_model::SessionDocumentId(key.source.document_id), key.source.revision);
        wrap.paint_search(frame, |range| {
            let index = hits.partition_point(|hit| hit.offset.saturating_add(hit.len) < range.start);
            hits[index..].iter().take_while(|hit| hit.offset < range.end).any(|hit| {
                if hit.len == 0 {
                    range.start <= hit.offset && hit.offset < range.end
                } else {
                    hit.offset < range.end && range.start < hit.offset.saturating_add(hit.len)
                }
            })
        });
    }
}
pub(super) fn draw_prepared(
    frame: &mut ratatui::Frame,
    host: &mut SearchHost,
    view: &Workspace,
    layout: kwil_core_commands::settings::TabLayout,
    wrap: Option<&wrap_ui::Host>,
    prepared: bool,
) {
    host.painted = None;
    let bounds = frame.area();
    let geometry = tabs::geometry(view, bounds.width, bounds.height, layout);
    let body = geometry.body;
    // Recolour existing cells: syntax foreground, tabs and wide-cell geometry
    // stay in the normal text renderer. No snapshot reads or search on draw.
    let hit = Color::Rgb(0x73, 0x59, 0x16);
    if let Some(wrap) = wrap {
        paint_prepared_hits(frame, host, wrap);
    }
    for row in 0..if view.hex_active() || prepared { 0 } else { view.rows().min(body.height) } {
        for range in host.panel.highlight_columns(view, row, body.width.saturating_sub(8)) {
            for column in range {
                let x = bounds.x + body.x as u16 + 8 + column as u16;
                let y = bounds.y + body.y as u16 + row as u16;
                if x < bounds.right() && y < bounds.bottom() {
                    let cell = &mut frame.buffer_mut()[(x, y)];
                    // Selection remains distinguishable on top of matches.
                    if cell.bg == Color::Reset {
                        cell.set_bg(hit);
                    }
                }
            }
        }
    }
    if !view.hex_active() && body.width != 0 && body.height != 0 {
        for (index, count) in host.panel.signal().iter().enumerate().filter(|(_, count)| **count != 0) {
            let _ = count;
            let x = bounds.x + body.x as u16 + body.width as u16 - 1;
            let y = bounds.y + body.y as u16 + (index * body.height / host.panel.signal().len()) as u16;
            frame.buffer_mut()[(x, y)].set_bg(hit);
        }
    }
    if !host.is_open() {
        return;
    }
    let Some(area) = card(bounds, &host.panel) else { return };
    let mut painted = Painted {
        bounds,
        area,
        epoch: host.panel.epoch(),
        origin: Origin::capture(view),
        fields: Vec::with_capacity(4),
        rows: Vec::new(),
    };
    let style = Style::default().fg(Color::Rgb(0xd6, 0xe4, 0xf0)).bg(Color::Rgb(0x08, 0x0d, 0x18));
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(Paragraph::new("").style(style), area);
    if area.width < 12 || area.height < 3 {
        frame.render_widget(Paragraph::new("Esc cancel").style(style), area);
        host.painted = Some(painted);
        return;
    }
    let mut caret = None;
    let fields = visible_fields(&host.panel, area);
    for (row, field) in fields.iter().enumerate() {
        if row as u16 >= area.height.saturating_sub(2) {
            break;
        }
        let field_area = Rect { x: area.x, y: area.y + row as u16, width: area.width, height: 1 };
        let (text, cursor) = host.panel.text(*field);
        let (text, column) = window(text, cursor, area.width.saturating_sub(10) as usize);
        frame.render_widget(
            Paragraph::new(format!(
                "{} {:<7} {}",
                if *field == host.panel.field() { ">" } else { " " },
                field_label(*field),
                text
            ))
            .style(style),
            field_area,
        );
        painted.fields.push((field_area, *field));
        if *field == host.panel.field() {
            caret = Some((area.x + 10 + column.min(area.width.saturating_sub(11) as usize) as u16, field_area.y));
        }
    }
    let options = host.panel.options();
    let on = |enabled| if enabled { "on" } else { "off" };
    if host.files_mode() {
        let first = fields.len() as u16;
        frame.render_widget(
            Paragraph::new(format!(
                "Alt R regex:{}  C case:{}  W word:{}",
                on(options.regex),
                on(options.case_sensitive),
                on(options.whole_word)
            ))
            .style(style),
            Rect { x: area.x, y: area.y + first, width: area.width, height: 1 },
        );
        let (first_row, first_y, rows) = result_window(&host.panel, area);
        let page = host.session.as_ref().map(|session| session.state());
        let first_result = page.map_or(0, |state| state.file_first);
        let page_end = first_result.saturating_add(host.panel.results().len() as u64);
        frame.render_widget(
            Paragraph::new(format!(
                "{} | rows {}–{}",
                window(host.panel.status(), 0, area.width as usize).0,
                if page_end == 0 { 0 } else { first_result + 1 },
                page_end
            ))
            .style(style),
            Rect { x: area.x, y: area.y + first + 1, width: area.width, height: 1 },
        );
        for (visible, (index, row)) in host.panel.results().iter().enumerate().skip(first_row).take(rows).enumerate() {
            let selected = index == host.panel.selected();
            // Grid expansion escapes controls, so file names/previews cannot
            // inject terminal controls or split a row. Native path authority
            // remains solely in the SearchAction, never this display string.
            let (label, _) = window(&row.label, 0, area.width.saturating_sub(2) as usize);
            frame.render_widget(
                Paragraph::new(format!("{} {label}", if selected { ">" } else { " " })).style(if selected {
                    style.bg(Color::Rgb(0x1c, 0x35, 0x50))
                } else if !row.is_hit {
                    style.fg(Color::Rgb(0xff, 0xb0, 0x80))
                } else {
                    style
                }),
                Rect { x: area.x, y: area.y + first_y + visible as u16, width: area.width, height: 1 },
            );
            if row.is_hit
                && let Some(session) = &host.session
                && let Some(action) = session.file_action(index, 0)
                && host.panel.validate_action(session, view, &action)
            {
                painted.rows.push((
                    Rect { x: area.x, y: area.y + first_y + visible as u16, width: area.width, height: 1 },
                    action,
                ));
            }
        }
        let hint = if host.panel.folder_preview() && area.width >= 40 {
            "Enter toggle  Alt+Enter matches/files  Ctrl+Shift+Enter apply  Esc cancel"
        } else if area.width < 24 {
            "Esc cancel  Tab field"
        } else if area.width < 40 {
            "Esc cancel  Enter open  PgUp/Dn"
        } else if area.width < 60 {
            "Enter open  PgUp/Dn page  Esc cancel"
        } else {
            "↑↓ select  Enter/click open  PgUp/Dn page  Tab field  Esc cancel"
        };
        frame.render_widget(
            Paragraph::new(hint).style(style),
            Rect { x: area.x, y: area.bottom() - 1, width: area.width, height: 1 },
        );
        if let Some(caret) = caret {
            frame.set_cursor_position(caret);
        }
        host.painted = Some(painted);
        return;
    }
    let lines = [
        format!(
            "Alt R regex:{}  C case:{}  W word:{}  S selection:{}",
            on(options.regex),
            on(options.case_sensitive),
            on(options.whole_word),
            on(options.in_selection)
        ),
        host.panel.status().to_owned(),
        if host.panel.mode() == SearchMode::Files {
            "Enter toggle file  Ctrl Enter preview  Ctrl Shift Enter apply  PgUp/PgDn page  Esc cancel".into()
        } else if host.panel.mode() == SearchMode::Replace {
            "Enter next  Shift Enter previous  Ctrl Enter replace  Ctrl Shift Enter all  Tab field  Esc close".into()
        } else {
            "Enter/F3 next  Shift Enter/F3 previous  Tab field  Esc close".into()
        },
    ];
    let first = fields.len() as u16;
    for (row, text) in lines.iter().enumerate() {
        if first + row as u16 >= area.height {
            break;
        }
        frame.render_widget(
            Paragraph::new(text.as_str()).style(style),
            Rect { x: area.x, y: area.y + first + row as u16, width: area.width, height: 1 },
        );
    }
    if let Some(caret) = caret {
        frame.set_cursor_position(caret);
    }
    host.painted = Some(painted);
}

pub(super) fn mouse(
    host: &mut SearchHost,
    view: &mut Workspace,
    keys: &mut KeymapEngine,
    event: &event::MouseEvent,
    bounds: Rect,
) -> bool {
    let input = match event.kind {
        MouseEventKind::ScrollDown if host.files_mode() => SearchInput::RowNext,
        MouseEventKind::ScrollUp if host.files_mode() => SearchInput::RowPrevious,
        MouseEventKind::ScrollDown => SearchInput::Next,
        MouseEventKind::ScrollUp => SearchInput::Previous,
        MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
            let Some(painted) = host.painted.take() else {
                host.notice(view, "Search click cancelled: wait for the panel to redraw".into());
                return true;
            };
            if !host.is_open()
                || painted.bounds != bounds
                || painted.epoch != host.panel.epoch()
                || !painted.origin.matches(view)
            {
                host.notice(view, "Search click cancelled: its painted layout, query, tab or cursor changed".into());
                return true;
            }
            let point = (event.column, event.row).into();
            if !painted.area.contains(point) {
                SearchInput::Cancel
            } else if let Some((_, field)) = painted.fields.iter().find(|(rect, _)| rect.contains(point)) {
                SearchInput::Focus(*field)
            } else {
                if let Some((index, (_, action))) =
                    painted.rows.into_iter().enumerate().find(|(_, (rect, _))| rect.contains(point))
                {
                    host.origin = Some(painted.origin);
                    if host.panel.folder_preview() {
                        let row = if let SearchAction::OpenFile { path, .. } = &action {
                            host.session.as_ref().and_then(|session| session.state().files.iter().position(|row| matches!(row, kwil_view_model::search_session::FileEvent::Hit(hit) if hit.path == *path))).unwrap_or(index)
                        } else {
                            index
                        };
                        host.input(view, keys, SearchInput::SelectRow(row));
                    } else {
                        host.action(view, keys, action);
                    }
                }
                return true;
            }
        }
        _ => return true,
    };
    host.input(view, keys, input);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use kwil_core_commands::{Binding, Context};
    use std::{path::PathBuf, time::Instant};

    struct Harness {
        host: SearchHost,
        view: Workspace,
        keys: KeymapEngine,
        settings: Settings,
        rx: mpsc::Receiver<Msg>,
        document: DocumentLane,
        budget: AllocationBudget,
        root: PathBuf,
        wrap: Option<wrap_ui::Runtime>,
        wake: mpsc::Sender<Msg>,
        wrap_body: Rect,
    }
    impl Harness {
        fn new(text: &str) -> Self {
            let mut view = Workspace::new(View::new(None)).unwrap();
            view.set_rows(12);
            let root = crate::test_support::directory("kwil-tui-search").unwrap();
            let (tx, rx) = mpsc::channel();
            let budget = AllocationBudget::default();
            let mut document = DocumentLane::new(&budget).unwrap();
            let document_tx = tx.clone();
            document
                .started(view.start_bounded_document_worker_at(Some(root.clone()), &budget, move || {
                    document_tx
                        .send(Msg::DocumentReady)
                        .map_err(|_| std::io::Error::other("search fixture wake closed"))
                }))
                .unwrap();
            let settings = Settings::default();
            let keys = KeymapEngine::new(settings.keymap, &settings.bindings).unwrap();
            let mut harness = Self {
                host: SearchHost::default(),
                view,
                keys,
                settings,
                rx,
                document,
                budget,
                root,
                wrap: None,
                wake: tx.clone(),
                wrap_body: Rect::new(0, 1, 12, 12),
            };
            harness.until_stage("initial workspace recovery and editor", |h| {
                h.view.recovery_ready() && h.view.editor().is_some()
            });
            harness
                .view
                .execute("edit.insert", &CommandArgs { text: Some(text.into()), ..Default::default() }, 1)
                .unwrap();
            harness.view.sync_all();
            harness.receipts();
            harness.host.start(&mut harness.view, &mut harness.keys, move || {
                let _ = tx.send(Msg::SearchReady);
            });
            harness
        }
        fn dispatch(&mut self, message: Msg) {
            match message {
                Msg::WrapReady => {
                    self.wrap.as_mut().expect("wrap wake has a registered runtime").ready(&mut self.view);
                }
                Msg::SearchReady => {
                    self.host.ready(&mut self.view, &mut self.keys);
                }
                Msg::DocumentReady => {
                    self.document.ready(&mut self.view, &mut self.host, &mut self.keys).unwrap();
                }
                _ => panic!("unexpected headless message"),
            }
            self.host.sync(&mut self.view, &mut self.keys);
            self.sync_wrap();
        }
        fn sync_wrap(&mut self) {
            if let Some(wrap) = &mut self.wrap {
                wrap.sync(&mut self.view, self.wrap_body, self.host.is_open());
                self.host.body_gate(wrap.gate(), wrap.closed() || self.view.wrap_input_blocked());
            }
        }
        fn enable_wrap(&mut self) {
            self.settings.editor.word_wrap = true;
            self.view.set_body_policy(kwil_view_model::ViewBodyPolicy::Prepared);
            self.view.set_editor_settings(&self.settings);
            self.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
            let sender = self.wake.clone();
            let mut wrap = wrap_ui::Runtime::new(
                wrap_ui::Host::with_budget(self.budget.clone(), move || {
                    let _ = sender.send(Msg::WrapReady);
                })
                .unwrap(),
            );
            wrap.attach(&mut self.view).unwrap();
            self.wrap = Some(wrap);
            self.sync_wrap();
            self.until_stage("prepared first page", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        }
        /// Down to the last row on screen: the next step needs the worker.
        fn reach_last_row(&mut self, key: KeyCode, modifiers: KeyModifiers) -> u64 {
            let page = self.wrap.as_ref().unwrap().host().unwrap().page().unwrap();
            let rows = page.rows().len() as u64;
            assert!(rows > 1 && !page.at_end, "the fixture needs text below the screen: {rows} rows");
            for row in 1..rows {
                self.press(key, modifiers);
                assert_eq!(self.selection(), row * 4..row * 4, "a row on screen is reached at once");
                assert_eq!(self.wrap.as_ref().unwrap().gate(), kwil_view_model::wrap_session::MutationGate::Allowed);
            }
            rows
        }
        fn until(&mut self, ready: impl Fn(&Self) -> bool) {
            self.until_stage("worker condition", ready);
        }
        fn until_stage(&mut self, stage: &str, ready: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready(self) {
                let message = self.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or_else(
                    |error| {
                        // Failure-only, bounded cached state: no source reads,
                        // extra worker wakes or retained document owners.
                        let tabs: Vec<_> = self
                            .view
                            .session()
                            .tabs()
                            .iter()
                            .take(8)
                            .map(|tab| {
                                let view = self.view.view(tab.id);
                                (
                                    tab.id,
                                    self.view.document_busy(tab.id),
                                    self.view.binary_offer_pending(tab.id),
                                    view.and_then(|view| view.editor()).map(|editor| editor.primary_cursor().selection()),
                                    view.map(|view| view.notice().chars().take(256).collect::<String>()),
                                )
                            })
                            .collect();
                        panic!(
                            "bounded real TUI worker wake ({stage}): {error:?}; active={:?}; search_pending={} count={:?}; recovery_ready={} file_prompt={} binary_offer={}; tabs(id,busy,binary_pending,cursor,notice)={tabs:?}",
                            self.view.active_id(),
                            self.host.panel.is_pending(),
                            self.host.panel.count(),
                            self.view.recovery_ready(),
                            self.view.file_prompt().is_some(),
                            self.view.binary_offer().is_some(),
                        );
                    },
                );
                self.dispatch(message);
            }
        }
        fn receipts(&mut self) {
            self.until_stage("edit and recovery receipts", |h| {
                !h.view.search_replacement_pending()
                    && h.view.recovery_notice().is_none()
                    && h.view.editor().is_some_and(|editor| !editor.has_pending_edit_receipt())
            });
        }
        fn settle(&mut self) {
            self.until_stage("search panel completion", |h| !h.host.panel.is_pending());
        }
        fn press(&mut self, code: KeyCode, modifiers: KeyModifiers) -> KeyResult {
            self.sync_wrap();
            let intent = key(
                &mut self.host,
                &mut self.view,
                KeyEvent::new(code, modifiers),
                &mut self.keys,
                &self.settings,
                Duration::ZERO,
            );
            let intent = resolve(&mut self.host, &mut self.view, &mut self.keys, &self.settings, intent);
            self.sync_wrap();
            let intent = resolve_wrap(&mut self.view, self.wrap.as_mut(), intent, Duration::ZERO, self.settings.keymap);
            if let Some(wrap) = &self.wrap {
                self.host.body_gate(wrap.gate(), wrap.closed() || self.view.wrap_input_blocked());
            }
            self.host.sync(&mut self.view, &mut self.keys);
            self.sync_wrap();
            intent
        }
        fn ctrl(&mut self, c: char) {
            self.press(KeyCode::Char(c), KeyModifiers::CONTROL);
        }
        fn type_text(&mut self, text: &str) {
            for c in text.chars() {
                self.press(KeyCode::Char(c), KeyModifiers::NONE);
            }
        }
        fn query(&mut self, text: &str) {
            self.ctrl('a');
            self.type_text(text);
            self.settle();
        }
        fn command(&mut self, id: &'static str) {
            let VimResult::Command(call) = self.keys.invoke_named(id) else { panic!("registered search command") };
            let intent = invoke(&mut self.view, call, false, Duration::ZERO, self.settings.keymap);
            assert!(matches!(
                resolve(&mut self.host, &mut self.view, &mut self.keys, &self.settings, intent),
                KeyResult::Changed(true)
            ));
        }
        fn bytes(&self) -> Vec<u8> {
            let snapshot = self.view.editor().unwrap().document().snapshot();
            snapshot.chunks(0..snapshot.len()).unwrap().flat_map(|chunk| chunk.unwrap().to_vec()).collect()
        }
        fn selection(&self) -> std::ops::Range<u64> {
            self.view.editor().unwrap().primary_cursor().selection()
        }
        fn render(&mut self, width: u16, height: u16) -> ratatui::Terminal<ratatui::backend::TestBackend> {
            if self.wrap.is_some() {
                self.wrap_body = wrap_body_rect(&self.view, width, height, self.settings.tabs.layout);
                self.sync_wrap();
            }
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    if let Some(wrap) = &self.wrap {
                        let prepared = wrap.owns_body(&self.view);
                        let status = prepared.then(|| wrap.status(&self.view));
                        let layout = self.settings.tabs.layout;
                        tabs::draw_prepared(frame, &self.view, layout, &[], prepared, status.as_deref());
                        if let Some(host) = wrap.host()
                            && let Some(key) = host.key()
                        {
                            host.draw(frame, &wrap_ui::Paint::empty(key));
                        }
                        draw_prepared(frame, &mut self.host, &self.view, layout, wrap.host(), prepared);
                    } else {
                        tabs::draw(frame, &self.view, self.settings.tabs.layout);
                        draw(frame, &mut self.host, &self.view, self.settings.tabs.layout);
                    }
                })
                .unwrap();
            terminal
        }
        fn files(&mut self, root: PathBuf, query: &str) {
            self.host.root_ready(&mut self.view, &mut self.keys, root);
            self.press(KeyCode::Char('f'), KeyModifiers::CONTROL | KeyModifiers::SHIFT);
            assert_eq!(self.host.panel.mode(), SearchMode::Files, "actual configured folder command dispatch");
            self.query(query);
        }
        fn field(&mut self, field: SearchField, text: &str) {
            self.host.input(&mut self.view, &mut self.keys, SearchInput::Focus(field));
            self.ctrl('a');
            // Bracketed paste uses this same bounded input dispatcher.
            self.host.input(&mut self.view, &mut self.keys, SearchInput::Text(text));
            self.settle();
        }
        fn click(&mut self, column: u16, row: u16, width: u16, height: u16) {
            assert!(mouse(
                &mut self.host,
                &mut self.view,
                &mut self.keys,
                &event::MouseEvent {
                    kind: MouseEventKind::Down(event::MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE
                },
                Rect::new(0, 0, width, height)
            ));
        }
        fn finish(self) {
            let root = self.root.clone();
            let deadline = Instant::now() + Duration::from_secs(35);
            let cleanup = std::thread::spawn(move || {
                test_support::expect_cleanup(shutdown_bounded_workspace(
                    self.view,
                    self.host,
                    self.rx,
                    self.document,
                    self.wrap,
                    None,
                    deadline,
                ))
            });
            cleanup.join().unwrap();
            assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
            assert!(root.file_name().unwrap().to_string_lossy().starts_with("kwil-tui-search-"));
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    fn binding(keys: &str, command: &str, context: Option<Context>) -> Binding {
        Binding { keys: keys.into(), command: command.into(), context, mode: None }
    }

    #[test]
    fn palette_native_interaction_acceptance() {
        use kwil_view_model::palette_session::{PaletteInput, PaletteSession};
        let mut h = Harness::new("");
        let tree = h.root.join("palette-workspace");
        std::fs::create_dir(&tree).unwrap();
        let file = tree.join("palette-target.txt");
        let expected = b"first line\nsecond line\nthird line\nfourth line\n";
        std::fs::write(&file, expected).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut palette = PaletteSession::new(
            tree,
            std::sync::Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let fresh = |palette: &mut PaletteSession| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                palette.worker_ready();
                if palette.model().results_are_fresh() && palette.model().rows().len() == 1 {
                    break;
                }
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("palette worker wake");
            }
        };
        let press = |h: &mut Harness, palette: &mut PaletteSession, code| {
            let intent = palette_ui::key(
                &mut h.view,
                palette,
                KeyEvent::new(code, KeyModifiers::NONE),
                &mut h.keys,
                Duration::ZERO,
                h.settings.keymap,
            );
            match intent {
                KeyResult::File(command) => {
                    h.view.file_command(command).unwrap();
                }
                KeyResult::Changed(true) => {}
                _ => panic!("unexpected palette intent"),
            }
        };
        let text = |h: &mut Harness, palette: &mut PaletteSession, value: &str| {
            for c in value.chars() {
                press(h, palette, KeyCode::Char(c));
            }
        };
        let capture = |h: &mut Harness, palette: &PaletteSession, name: &str| {
            // Match the runtime's viewport setup on every active-tab change.
            let geometry = tabs::geometry(&h.view, 100, 24, h.settings.tabs.layout);
            h.view.set_rows(geometry.body.height);
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
            terminal
                .draw(|frame| {
                    tabs::draw(frame, &h.view, h.settings.tabs.layout);
                    palette_ui::draw(frame, palette.model(), palette.is_scanning(), &h.keys);
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let mut screen = String::new();
            for row in buffer.content.chunks(100) {
                for cell in row {
                    screen.push_str(cell.symbol());
                }
                screen.push('\n');
            }
            if let Some(dir) = std::env::var_os("KWIL_TUI_CAPTURE_DIR") {
                let dir = PathBuf::from(dir);
                std::fs::write(dir.join(format!("{name}.txt")), &screen).unwrap();
                let cells: String = buffer
                    .content
                    .iter()
                    .map(|cell| format!("{:?}|{:?}|{}\n", cell.fg, cell.bg, cell.symbol()))
                    .collect();
                std::fs::write(dir.join(format!("{name}.cells")), cells).unwrap();
            }
            screen
        };
        palette_ui::open(&mut h.view, Some(&mut palette), &mut h.keys, "");
        text(&mut h, &mut palette, "palette-target");
        fresh(&mut palette);
        assert_eq!(
            palette.model().rows()[0].action,
            kwil_core_commands::palette::PaletteAction::OpenFile(file.clone())
        );
        assert!(capture(&mut h, &palette, "tui-files").contains("palette-target.txt"));
        press(&mut h, &mut palette, KeyCode::Enter);
        h.until_stage("palette file opened", |h| {
            h.view.editor().is_some_and(|e| e.document().path() == Some(file.as_path()))
                && !h.view.document_busy(h.view.active_id())
        });
        assert!(!palette.model().is_open());
        let opened = capture(&mut h, &palette, "tui-opened");
        assert!(opened.contains("first line") && opened.contains("third line"), "opened file body must be visible");

        palette_ui::open(&mut h.view, Some(&mut palette), &mut h.keys, "");
        text(&mut h, &mut palette, ":3");
        assert!(capture(&mut h, &palette, "tui-line").contains(":3"));
        press(&mut h, &mut palette, KeyCode::Enter);
        assert_eq!(h.selection(), 23..23);
        capture(&mut h, &palette, "tui-goto");

        palette_ui::open(&mut h.view, Some(&mut palette), &mut h.keys, ">");
        text(&mut h, &mut palette, "New File");
        fresh(&mut palette);
        assert!(capture(&mut h, &palette, "tui-commands").contains("New File"));
        let count = h.view.session().tabs().len();
        press(&mut h, &mut palette, KeyCode::Enter);
        assert_eq!(h.view.session().tabs().len(), count + 1);
        assert!(h.view.editor().unwrap().document().path().is_none());
        capture(&mut h, &palette, "tui-new");

        palette_ui::open(&mut h.view, Some(&mut palette), &mut h.keys, "");
        text(&mut h, &mut palette, "#palette-target");
        fresh(&mut palette);
        capture(&mut h, &palette, "tui-tabs");
        press(&mut h, &mut palette, KeyCode::Enter);
        assert_eq!(h.view.editor().unwrap().document().path(), Some(file.as_path()));
        assert_eq!(h.selection(), 23..23);
        capture(&mut h, &palette, "tui-switched");

        palette_ui::open(&mut h.view, Some(&mut palette), &mut h.keys, "");
        // Crossterm Event::Paste dispatches this exact bounded query input;
        // bracketed paste does not consult the host clipboard.
        let intent = palette_ui::input(
            &mut h.view,
            &mut palette,
            &mut h.keys,
            PaletteInput::Text("palette-target"),
            Duration::ZERO,
            h.settings.keymap,
        );
        assert!(matches!(intent, KeyResult::Changed(true)));
        assert_eq!(palette.model().query(), "palette-target");
        assert_eq!(h.bytes(), expected, "paste must leave the document bytes unchanged");
        assert_eq!(h.selection(), 23..23, "paste must leave the document caret unchanged");
        fresh(&mut palette);
        capture(&mut h, &palette, "tui-paste");
        let before = (h.view.active_id(), h.view.session().tabs().len(), h.selection(), h.bytes());
        press(&mut h, &mut palette, KeyCode::Esc);
        assert!(!palette.model().is_open());
        assert_eq!((h.view.active_id(), h.view.session().tabs().len(), h.selection(), h.bytes()), before);
        capture(&mut h, &palette, "tui-escape");
        assert_eq!(std::fs::read(&file).unwrap(), expected);
        for handle in palette.stop() {
            handle.join().unwrap();
        }
        h.finish();
    }

    #[test]
    fn folder_replace_match_exclusion_closed_preserves_encoding_and_endings() {
        let mut h = Harness::new("");
        let tree = h.root.join("match-closed");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("utf16.txt");
        let encoded =
            |text: &str| [vec![0xff, 0xfe], text.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        let original = format!("{}needle\n", "needle\r\n".repeat(33));
        std::fs::write(&path, encoded(&original)).unwrap();
        h.files(tree, "needle");
        h.field(SearchField::Replacement, "changed");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        h.press(KeyCode::Enter, KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.results().len(), 32, "preview a bounded page of matches");
        h.press(KeyCode::PageDown, KeyModifiers::NONE);
        h.settle();
        assert_eq!(h.host.panel.results().len(), 2);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(0));
        h.press(KeyCode::PageUp, KeyModifiers::NONE);
        h.settle();
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(0));
        h.press(KeyCode::Enter, KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.results().len(), 1, "return to the file list with exclusions retained");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(0));
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(0));
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        let expected = format!("needle\r\n{}needle\r\nchanged\n", "changed\r\n".repeat(31));
        assert_eq!(std::fs::read(path).unwrap(), encoded(&expected));
        assert!(h.host.panel.status().contains("2 matches excluded"));
        h.finish();
    }

    #[test]
    fn folder_replace_match_exclusion_changed_file_is_skipped() {
        let mut h = Harness::new("");
        let tree = h.root.join("match-changed");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("changed.txt");
        std::fs::write(&path, b"needle needle").unwrap();
        h.files(tree, "needle");
        h.field(SearchField::Replacement, "changed");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        h.press(KeyCode::Enter, KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.results().len(), 2);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(1));
        std::fs::write(&path, b"externally changed").unwrap();
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        assert_eq!(std::fs::read(&path).unwrap(), b"externally changed");
        assert!(h.host.panel.status().contains("1 skipped"));
        assert!(h.host.panel.results()[0].label.contains("changed.txt"), "listed with the reason");
        std::fs::write(&path, b"needle needle").unwrap();
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        h.settle();
        assert!(h.host.panel.status().contains("Replacement cancelled"));
        assert!(h.host.panel.status().contains("applied"), "cancellation reports partial apply counts");
        h.finish();
    }

    #[test]
    fn folder_replace_match_exclusion_open_is_dirty_and_undoable() {
        let mut h = Harness::new("");
        let tree = h.root.join("match-open");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("open.txt");
        std::fs::write(&path, b"needle needle").unwrap();
        h.view
            .open_files(kwil_core_workspace::instance::OpenFiles {
                files: vec![kwil_core_workspace::instance::OpenFile { path: path.clone(), line: None, column: None }],
                wait: None,
            })
            .unwrap();
        h.until(|h| h.view.editor().is_some_and(|e| e.document().path() == Some(path.as_path())));
        h.files(tree, "needle");
        h.field(SearchField::Replacement, "changed");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        h.press(KeyCode::Enter, KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.results().len(), 2);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(1));
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"changed needle");
        assert!(h.view.editor().unwrap().document().is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"needle needle");
        h.view.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
        h.view.sync_all();
        h.receipts();
        assert_eq!(h.bytes(), b"needle needle");
        h.finish();
    }

    #[test]
    fn folder_replace_preview_exclusion_and_atomic_closed_apply() {
        let mut h = Harness::new("retain editor");
        let tree = h.root.join("replace");
        std::fs::create_dir(&tree).unwrap();
        let a = tree.join("a.txt");
        let b = tree.join("b.txt");
        std::fs::write(&a, b"x12\r\nx34\n").unwrap();
        std::fs::write(&b, b"x56\n").unwrap();
        h.settings.search.regex = true;
        h.files(tree, "x([0-9]+)");
        h.field(SearchField::Replacement, "y${1}$$");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        assert!(h.host.panel.folder_preview());
        assert_eq!(h.host.panel.count(), (3, true));
        let excluded = h.host.panel.results().iter().position(|r| r.label.contains("b.txt")).unwrap();
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectRow(excluded));
        let frame = h.render(120, 24);
        let display: String = frame.backend().buffer().content.iter().map(|c| c.symbol()).collect();
        assert!(display.contains("[ ] b.txt"));
        assert!(display.contains("matches"));
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        assert_eq!(std::fs::read(&a).unwrap(), b"y12$\r\ny34$\n");
        assert_eq!(std::fs::read(&b).unwrap(), b"x56\n");
        assert!(h.host.panel.status().contains("1 file applied"));
        assert_eq!(h.bytes(), b"retain editor");
        h.finish();
    }
    #[test]
    fn folder_replace_changed_file_is_reported_and_cancel_stops_following_files() {
        let mut h = Harness::new("");
        let tree = h.root.join("changed-replace");
        std::fs::create_dir(&tree).unwrap();
        let a = tree.join("a.txt");
        let b = tree.join("b.txt");
        std::fs::write(&a, b"needle\n").unwrap();
        std::fs::write(&b, b"needle\n").unwrap();
        h.files(tree.clone(), "needle");
        h.field(SearchField::Replacement, "changed");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        std::fs::write(&b, b"new contents\n").unwrap();
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        assert_eq!(std::fs::read(&a).unwrap(), b"changed\n");
        assert_eq!(std::fs::read(&b).unwrap(), b"new contents\n");
        assert!(h.host.panel.status().contains("1 skipped"));
        assert!(h.host.panel.results()[0].label.starts_with("Skipped b.txt: "), "listed with the reason");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(tree.join(name), b"needle\n").unwrap();
        }
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        assert_eq!(h.host.panel.count(), (3, true));
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        // Deliver the cancelled scan's wake; cancellation cannot enqueue a second file.
        h.command("search.find");
        h.query("absent");
        h.settle();
        let written = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .filter(|name| std::fs::read(tree.join(name)).unwrap() != b"needle\n")
            .count();
        assert!(written <= 1);
        h.finish();
    }

    #[test]
    fn folder_replace_preview_shutdown_releases_manifest_without_writing() {
        let mut h = Harness::new("");
        let tree = h.root.join("preview-shutdown");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("a.txt");
        std::fs::write(&path, b"needle\n").unwrap();
        h.files(tree, "needle");
        h.field(SearchField::Replacement, "changed");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        assert!(h.host.panel.folder_preview());
        assert_eq!(std::fs::read(path).unwrap(), b"needle\n");
        h.finish();
    }

    #[test]
    fn folder_replace_template_edit_invalidates_an_unread_preview_completion() {
        let mut h = Harness::new("");
        let tree = h.root.join("template-race");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("a.txt");
        std::fs::write(&path, b"needle\n").unwrap();
        h.files(tree, "needle");
        h.field(SearchField::Replacement, "old");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::ReplaceNext);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Focus(SearchField::Replacement));
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectAll);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Text("new"));
        h.settle();
        assert!(
            !h.host.panel.folder_preview(),
            "an old template cannot be applied under newly displayed replacement text"
        );
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        assert_eq!(std::fs::read(path).unwrap(), b"new\n");
        h.finish();
    }

    #[test]
    fn folder_replace_open_document_stays_dirty_and_undoable() {
        let mut h = Harness::new("");
        let tree = h.root.join("open-replace");
        std::fs::create_dir(&tree).unwrap();
        let path = tree.join("open.txt");
        std::fs::write(&path, b"x1\n").unwrap();
        h.view
            .open_files(kwil_core_workspace::instance::OpenFiles {
                files: vec![kwil_core_workspace::instance::OpenFile { path: path.clone(), line: None, column: None }],
                wait: None,
            })
            .unwrap();
        h.until(|h| h.view.editor().is_some_and(|e| e.document().path() == Some(path.as_path())));
        h.view.execute("edit.selectAll", &CommandArgs::default(), 1).unwrap();
        h.view.execute("edit.insert", &CommandArgs { text: Some("x2 x3\n".into()), ..Default::default() }, 1).unwrap();
        h.view.sync_all();
        h.receipts();
        h.settings.search.regex = true;
        h.files(tree, "x([0-9]+)");
        h.field(SearchField::Replacement, "y$1");
        h.press(KeyCode::Enter, KeyModifiers::CONTROL);
        h.settle();
        assert_eq!(h.host.panel.count(), (2, true));
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"y2 y3\n");
        assert!(h.view.editor().unwrap().document().is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"x1\n");
        h.view.execute("edit.undo", &CommandArgs::default(), 1).unwrap();
        h.view.sync_all();
        h.receipts();
        assert_eq!(h.bytes(), b"x2 x3\n");
        h.finish();
    }

    #[test]
    fn wrapped_real_keys_refuse_mutation_until_worker_publication_and_use_prepared_search_paint() {
        let mut h = Harness::new(&format!("abcdefghijklmnopqrstuvwxyz0123456789{}", "-".repeat(80)));
        h.enable_wrap();
        assert!(h.view.line(0).is_none(), "live prepared mode exposes no logical cache");
        let revision = h.view.editor().unwrap().document().revision();
        let rows = h.reach_last_row(KeyCode::Down, KeyModifiers::NONE);
        assert!(matches!(h.press(KeyCode::Down, KeyModifiers::NONE), KeyResult::Changed(true)));
        assert_eq!(h.wrap.as_ref().unwrap().gate(), kwil_view_model::wrap_session::MutationGate::RefusedPending);
        h.press(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(h.view.editor().unwrap().document().revision(), revision);
        let caret = (rows - 1) * 4;
        assert_eq!(h.selection(), caret..caret, "typing never applies at the old caret");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::ReplaceAll);
        assert!(h.view.notice().contains("Wrapped movement is pending"));
        assert_eq!(h.view.editor().unwrap().document().revision(), revision);
        h.until_stage("wrapped Down worker publication", |h| {
            h.selection() == (caret + 4..caret + 4)
                && h.wrap.as_ref().unwrap().gate() == kwil_view_model::wrap_session::MutationGate::Allowed
        });
        h.ctrl('f');
        h.query("ijkl");
        assert_eq!(h.host.panel.count(), (1, true));
        h.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(4)], 0).unwrap();
        h.sync_wrap();
        h.until_stage("prepared external cursor reveal", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        h.render(12, 16);
        h.until_stage("prepared resize page", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        let terminal = h.render(12, 16);
        assert!(h.view.line_source(0).is_none(), "paint never repopulates legacy text");
        assert!(
            h.wrap.as_ref().unwrap().host().unwrap().page().unwrap().rows().iter().all(|row| row.logical_line == 0)
        );
        let wrap = h.wrap.as_ref().unwrap().host().unwrap();
        let point = wrap.shared().caret(8, kwil_view_model::visual_rows::CaretAffinity::Downstream).unwrap();
        let geometry = wrap.geometry();
        let mut body = ratatui::Terminal::new(ratatui::backend::TestBackend::new(12, 16)).unwrap();
        body.draw(|frame| {
            wrap.draw(frame, &wrap_ui::Paint::empty(wrap.key().unwrap()));
            paint_prepared_hits(frame, &h.host, wrap);
        })
        .unwrap();
        assert_eq!(
            body.backend().buffer()[(geometry.text.x + point.cell, geometry.text.y + point.row as u16)].bg,
            Color::Rgb(0x65, 0x51, 0x20),
            "search paints prepared atom source spans with no logical cache"
        );
        assert_eq!(terminal.backend().buffer().area.width, 12);
        h.finish(); // typed document-worker settlement must precede disposal
    }

    fn screen(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let row = |y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        (0..buffer.area.height).map(|y| row(y) + "\n").collect()
    }

    #[test]
    fn text_whose_page_cannot_be_built_is_drawn_and_edited_without_word_wrap() {
        use kwil_view_model::visual_rows::MAX_SESSION_BYTES;
        let text: String = (0..40).map(|line| format!("line {line} with words that wrap\n")).collect();
        let mut h = Harness::new(&text);
        h.enable_wrap();
        let lent = h.budget.reserve_metadata(MAX_SESSION_BYTES - h.budget.retained_bytes() - 2048).unwrap();
        h.render(60, 16);
        h.until_stage("the text without word wrap", |h| !h.wrap.as_ref().unwrap().owns_body(&h.view));
        assert!(h.wrap.as_mut().unwrap().take_refused() && !h.wrap.as_mut().unwrap().take_refused());
        let shown = screen(&h.render(60, 16));
        assert!(shown.contains("line 0 with words that wrap"), "{shown}");
        assert_eq!(h.view.notice(), "Shown without word wrap: there is too much text for one screen");
        // The text behaves as it does without word wrap.
        h.press(KeyCode::Down, KeyModifiers::NONE);
        h.press(KeyCode::Char('x'), KeyModifiers::NONE);
        let shown = screen(&h.render(60, 16));
        assert!(shown.contains("xline 1 with words that wrap") && shown.contains("line 2 with"), "{shown}");
        // With the memory back, the next letter brings the wrapped rows.
        drop(lent);
        h.press(KeyCode::Char('y'), KeyModifiers::NONE);
        h.until_stage("wrapped rows", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        assert!(h.wrap.as_ref().unwrap().owns_body(&h.view) && h.view.line(0).is_none());
        assert_eq!(h.view.notice(), "", "it does not say so any more");
        assert!(screen(&h.render(60, 16)).contains("xyline 1"));
        h.receipts();
        h.finish();
    }

    #[test]
    fn every_tab_shows_its_text_after_wrapping_has_failed_for_good() {
        let mut h = Harness::new("the first text");
        h.enable_wrap();
        h.wrap.as_mut().unwrap().end();
        assert!(screen(&h.render(60, 16)).contains("the first text"));
        h.view.file_command("file.new").unwrap();
        h.view.set_rows(12);
        h.view.editor_mut().unwrap().settings.editor.word_wrap = true;
        let args = CommandArgs { text: Some("the second text".into()), ..Default::default() };
        h.view.execute("edit.insert", &args, 1).unwrap();
        let shown = screen(&h.render(60, 16));
        assert!(shown.contains("the second text"), "{shown}");
        assert_eq!(h.view.notice(), "Shown without word wrap: something went wrong");
        h.receipts();
        h.finish();
    }

    #[test]
    fn a_page_as_large_as_the_largest_terminal_is_drawn() {
        let text = "full rows of ordinary words, \u{65e5}\u{672c}\u{8a9e} e\u{301}\t".repeat(12_000);
        let mut h = Harness::new(&text);
        h.enable_wrap();
        let (width, height) = (1280, 290);
        h.wrap_body = wrap_body_rect(&h.view, width, height, h.settings.tabs.layout);
        h.sync_wrap();
        h.until_stage("the largest page", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        let shown = screen(&h.render(width, height));
        assert!(shown.lines().skip(1).take(280).all(|line| line.contains("ordinary")), "every row has its text");
        h.receipts();
        h.finish();
    }

    #[test]
    fn wrapped_keys_wait_for_a_motion_and_come_back_in_their_order() {
        let mut h = Harness::new(&"abcd".repeat(40));
        h.enable_wrap();
        h.reach_last_row(KeyCode::Down, KeyModifiers::NONE);
        h.press(KeyCode::Down, KeyModifiers::NONE);
        let key = |code| Msg::Input(crossterm::event::Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        let mut parked = crate::Parked::default();
        for letter in ['x', 'y'] {
            let msg = key(KeyCode::Char(letter));
            assert!(parked.takes(&msg, h.wrap.as_ref(), false), "{letter} would land on the old caret");
            parked.park(msg, &h.view, true);
        }
        let escape = key(KeyCode::Esc);
        assert!(parked.takes(&escape, h.wrap.as_ref(), false), "Escape comes after the letters");
        parked.park(escape, &h.view, true);
        assert!(!parked.takes(&key(KeyCode::Esc), h.wrap.as_ref(), false), "pressed again it ends the wait");
        assert!(parked.next(&mut h.view, h.wrap.as_mut()).is_none());
        h.until_stage("the row below the screen", |h| {
            h.wrap.as_ref().unwrap().gate() == kwil_view_model::wrap_session::MutationGate::Allowed
        });
        for code in [KeyCode::Char('x'), KeyCode::Char('y'), KeyCode::Esc] {
            let msg = parked.next(&mut h.view, h.wrap.as_mut()).expect("nothing is lost");
            assert!(matches!(&msg, Msg::Input(crossterm::event::Event::Key(key)) if key.code == code));
            assert!(!parked.takes(&msg, h.wrap.as_ref(), false), "it does not wait twice");
        }
        assert!(parked.next(&mut h.view, h.wrap.as_mut()).is_none());
        // With nothing before it, Escape stops the step, unless it leaves a mode of Vim.
        h.press(KeyCode::PageDown, KeyModifiers::NONE);
        let release = |code| {
            let released = KeyEvent::new_with_kind(code, KeyModifiers::NONE, crossterm::event::KeyEventKind::Release);
            Msg::Input(crossterm::event::Event::Key(released))
        };
        assert!(!parked.takes(&release(KeyCode::PageDown), h.wrap.as_ref(), false), "a release does nothing");
        assert_eq!(h.wrap.as_ref().unwrap().gate(), kwil_view_model::wrap_session::MutationGate::RefusedPending);
        assert!(!parked.takes(&key(KeyCode::Esc), h.wrap.as_ref(), false));
        assert!(parked.takes(&key(KeyCode::Esc), h.wrap.as_ref(), true));
        // Another tab in front: the letters stay with their own text.
        let first = h.view.active_id();
        let (q, r) = (KeyCode::Char('q'), KeyCode::Char('r'));
        for code in [q, r, KeyCode::Left, KeyCode::Backspace, KeyCode::Down, KeyCode::Backspace] {
            assert!(parked.takes(&key(code), h.wrap.as_ref(), false));
            parked.park(key(code), &h.view, true);
            assert!(!parked.takes(&release(code), h.wrap.as_ref(), false));
        }
        h.view.file_command("file.new").unwrap();
        assert!(parked.next(&mut h.view, h.wrap.as_mut()).is_none() && parked.input.is_empty());
        assert_eq!(h.view.editor().unwrap().document().buffer().len(), 0);
        assert!(h.view.activate(first));
        let text = String::from_utf8(h.bytes()).unwrap();
        assert!(
            text.contains('r') && !text.contains('q') && text.len() == 161,
            "Left and Backspace took the q: {text}"
        );
        h.sync_wrap();
        h.receipts();
        h.finish();
    }

    #[test]
    fn wrapped_typing_goes_on_after_a_step_that_failed() {
        use kwil_view_model::{visual_rows::MAX_SESSION_BYTES, wrap_session::MutationGate};
        let mut h = Harness::new(&"abcd".repeat(40));
        h.enable_wrap();
        h.reach_last_row(KeyCode::Down, KeyModifiers::NONE);
        let lent = h.budget.reserve_metadata(MAX_SESSION_BYTES - h.budget.retained_bytes() - 40_000).unwrap();
        h.press(KeyCode::Down, KeyModifiers::NONE);
        h.until_stage("the step fails", |h| h.wrap.as_ref().unwrap().gate() == MutationGate::RefusedFailed);
        drop(lent);
        let caret = h.selection().start as usize;
        h.press(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(h.bytes()[caret], b'x', "typed without Escape: {}", h.view.notice());
        h.receipts();
        h.finish();
    }

    #[test]
    fn wrapped_resolved_tombstone_custom_motion_and_palette_goto_share_the_busy_gate() {
        let mut h = Harness::new(&format!("{}\nsecond line", "abcdefghijklmnop".repeat(8)));
        h.enable_wrap();
        h.keys = KeymapEngine::new(
            Preset::VsCode,
            &[binding("down", "", Some(Context::Editor)), binding("ctrl+j", "motion.down", Some(Context::Editor))],
        )
        .unwrap();
        assert!(matches!(h.press(KeyCode::Down, KeyModifiers::NONE), KeyResult::Changed(false)));
        assert_eq!(h.wrap.as_ref().unwrap().gate(), kwil_view_model::wrap_session::MutationGate::Allowed);
        let rows = h.reach_last_row(KeyCode::Char('j'), KeyModifiers::CONTROL);
        h.press(KeyCode::Char('j'), KeyModifiers::CONTROL);
        assert_eq!(h.wrap.as_ref().unwrap().gate(), kwil_view_model::wrap_session::MutationGate::RefusedPending);
        let mut palette =
            kwil_view_model::palette_session::PaletteSession::new(h.root.clone(), std::sync::Arc::new(|| {})).unwrap();
        palette.open(":2").unwrap();
        let intent = palette_ui::input(
            &mut h.view,
            &mut palette,
            &mut h.keys,
            kwil_view_model::palette_session::PaletteInput::Accept,
            Duration::ZERO,
            Preset::VsCode,
        );
        assert!(matches!(&intent, KeyResult::BodyExecute("navigation.goToLine", _, _)));
        let _ = resolve_wrap(&mut h.view, h.wrap.as_mut(), intent, Duration::ZERO, Preset::VsCode);
        let caret = (rows - 1) * 4;
        assert_eq!(h.selection(), caret..caret, "palette GoTo cannot discard accepted movement");
        assert!(h.view.notice().contains("pending"));
        for handle in palette.stop() {
            handle.join().unwrap();
        }
        h.until_stage("custom bound visual motion", |h| h.selection().start > caret);
        h.finish();
    }

    #[test]
    fn wrapped_vim_jk_stays_logical_and_counted_gj_gk_uses_worker_visual_rows() {
        let mut h = Harness::new("abcdefghijklmnop\nsecond line");
        h.enable_wrap();
        h.settings.keymap = Preset::Vim;
        h.keys = KeymapEngine::new(Preset::Vim, &[]).unwrap();
        h.press(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(h.selection(), 17..17, "plain j moves to the next logical line");
        h.press(KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(h.selection(), 0..0);
        h.until_stage("logical Vim reveal", |h| h.wrap.as_ref().unwrap().host().unwrap().page().is_some());
        h.press(KeyCode::Char('2'), KeyModifiers::NONE);
        h.press(KeyCode::Char('g'), KeyModifiers::NONE);
        h.press(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(h.selection(), 8..8, "counted gj follows the rows on screen");
        h.press(KeyCode::Char('g'), KeyModifiers::NONE);
        h.press(KeyCode::Char('k'), KeyModifiers::NONE);
        assert_eq!(h.selection(), 4..4);
        h.finish();
    }

    #[test]
    fn accepted_wrap_exit_defers_palette_body_commands_even_after_wrap_is_disabled() {
        let mut h = Harness::new("retain text");
        h.enable_wrap();
        h.settings.editor.word_wrap = false;
        h.view.set_editor_settings(&h.settings);
        h.sync_wrap();
        h.view.begin_wrap_shutdown();
        assert!(h.view.wrap_input_blocked());
        let VimResult::Command(call) = h.keys.invoke_named("edit.selectAll") else { panic!("registered command") };
        let intent = invoke(&mut h.view, call, false, Duration::ZERO, Preset::VsCode);
        assert!(matches!(&intent, KeyResult::BodyInvoke(_, _)), "Workspace's exit gate survives View coercion");
        let _ = resolve_wrap(&mut h.view, h.wrap.as_mut(), intent, Duration::ZERO, Preset::VsCode);
        assert_eq!(h.selection(), 0..0, "failed/settling exit cannot mutate the old selection");
        h.finish();
    }

    #[test]
    fn folder_r1_resize_between_paint_and_click_cannot_reinterpret_a_row() {
        let mut h = Harness::new("original");
        let tree = h.root.join("paint-resize");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("hit.txt");
        std::fs::write(&path, "needle\n".repeat(8)).unwrap();
        h.files(tree, "needle");
        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        let original = h.view.active_id();
        // Narrow geometry displays one field instead of four. Recomputing
        // it at click time maps these painted row-one cells to row four.
        h.click(row.x + 2, row.y, 20, 20);
        assert_eq!(h.view.active_id(), original, "resize must reject the old painted click");
        assert!(h.host.panel.status().contains("painted layout"));
        assert!(h.host.is_open(), "a stale click cannot cancel or fall through to the editor");
        h.render(20, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        h.click(row.x + 2, row.y, 20, 20);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.until(|h| h.selection() == (0..0));
        h.finish();
    }

    #[test]
    fn folder_r1_unpainted_page_and_cursor_or_tab_changes_cannot_retarget_clicks() {
        let mut h = Harness::new("original");
        let tree = h.root.join("paint-page");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("many.txt");
        std::fs::write(&path, "needle\n".repeat(300)).unwrap();
        h.files(tree, "needle");
        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        let original = h.view.active_id();
        let old_first = h.host.session.as_ref().unwrap().state().file_first;
        h.press(KeyCode::PageUp, KeyModifiers::NONE);
        h.settle();
        assert_ne!(h.host.session.as_ref().unwrap().state().file_first, old_first);
        h.click(row.x + 2, row.y, 100, 20);
        assert_eq!(h.view.active_id(), original, "a new worker page was not painted for this click");

        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        h.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 2, head: 2, desired_column: None }], 0)
            .unwrap();
        h.click(row.x + 2, row.y, 100, 20);
        assert_eq!(h.view.active_id(), original, "a click cannot bless a newer cursor");
        assert_eq!(h.selection(), 2..2);

        h.render(100, 20);
        h.view.file_command("file.new").unwrap();
        let next = h.view.active_id();
        h.host.sync(&mut h.view, &mut h.keys);
        h.click(row.x + 2, row.y, 100, 20);
        assert_eq!(h.view.active_id(), next, "a click cannot bless a newer tab");
        assert_eq!(h.host.panel.count(), (300, true));

        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        let first = h.host.session.as_ref().unwrap().state().file_first;
        h.click(row.x + 2, row.y, 100, 20);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.until(|h| h.selection() == (first * 7..first * 7));
        h.finish();
    }

    #[test]
    fn checked_open_missing_path_preserves_exact_open_failure_stage() {
        let mut h = Harness::new("original");
        let failed = h.view.open_path(h.root.join("missing-parent/absent.txt")).unwrap();
        assert!(h.view.editor().is_none(), "actual checked-open placeholder has no editor");
        assert!(h.view.binary_offer_pending(failed), "checked open owns the pending source decision");
        h.until_stage("missing-path checked-open completion", |h| !h.view.binary_offer_pending(failed));
        assert_eq!(h.view.active_id(), failed);
        assert!(h.view.editor().is_none(), "failed checked open must not fabricate an editor");
        assert!(!h.view.document_busy(failed), "the error completion releases the checked-open flight");
        assert!(h.view.binary_offer().is_none(), "an unavailable source cannot offer a binary choice");
        assert!(
            h.view.notice().starts_with("Open failed:"),
            "missing-path failure belongs to open, not indexing: {}",
            h.view.notice()
        );

        // ROOT relocated the distinct legacy Indexed-error assertions, with
        // their exact error literal, to the model's guarded commit control:
        // guarded_index_failure_preserves_absent_editor_and_exact_stage_notice.
        // Frontend dependencies cannot inject source-bearing completions.
        h.finish();
    }

    #[test]
    fn checked_open_changed_startup_source_is_rejected_by_the_actual_worker() {
        let root = crate::test_support::directory("kwil-tui-search-changed-source").unwrap();
        let path = root.join("startup.txt");
        let preserved = root.join("preserved-original.txt");
        std::fs::write(&path, b"original tiny source\n").unwrap();
        let source = kwil_core_workspace::open_for_editing(&path).unwrap();
        let mut view = Workspace::new(View::new(Some((path.clone(), source)))).unwrap();
        let id = view.active_id();
        assert!(view.editor().is_none());
        // Replace path identity while preserving the exact old file and its
        // tiny immutable source. No mapped file is truncated or overwritten.
        std::fs::rename(&path, &preserved).unwrap();
        std::fs::write(&path, b"different replacement identity\n").unwrap();
        let budget = AllocationBudget::default();
        let mut document = DocumentLane::new(&budget).unwrap();
        let (sender, receiver) = mpsc::channel();
        document
            .started(view.start_bounded_document_worker_at(Some(root.join("recovery")), &budget, move || {
                sender.send(Msg::DocumentReady).map_err(|_| std::io::Error::other("changed-source fixture closed"))
            }))
            .unwrap();
        let mut search = SearchHost::default();
        let mut keys = KeymapEngine::new(Preset::VsCode, &[]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.recovery_ready() || view.binary_offer_pending(id) {
            assert!(matches!(
                receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap(),
                Msg::DocumentReady
            ));
            document.ready(&mut view, &mut search, &mut keys).unwrap();
        }
        assert_eq!(view.active_id(), id);
        assert!(view.editor().is_none(), "changed-source rejection cannot fabricate an indexed editor");
        assert!(!view.document_busy(id));
        assert!(view.binary_offer().is_none());
        assert!(
            view.notice().starts_with("Open failed:"),
            "startup checked-open retains its actual stage: {}",
            view.notice()
        );
        assert_eq!(std::fs::read(&preserved).unwrap(), b"original tiny source\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"different replacement identity\n");
        let deadline = Instant::now() + Duration::from_secs(35);
        std::thread::spawn(move || {
            test_support::expect_cleanup(shutdown_bounded_workspace(
                view, search, receiver, document, None, None, deadline,
            ))
        })
        .join()
        .unwrap();
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("kwil-tui-search-changed-source-"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn folder_r1_files_open_from_loading_and_failed_tabs_without_an_editor() {
        let mut h = Harness::new("original");
        let tree = h.root.join("editor-absent");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("hit.txt");
        std::fs::write(&path, "prefix\nneedle\n").unwrap();
        h.files(tree, "needle");
        let failed = h.view.open_path(h.root.join("missing-parent/absent.txt")).unwrap();
        assert!(h.view.editor().is_none(), "actual opening placeholder has no editor");
        h.host.sync(&mut h.view, &mut h.keys);
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        assert_ne!(h.view.active_id(), failed, "Files keyboard open is independent of the absent editor");
        h.until_stage("loading-tab result editor", |h| {
            h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path()))
        });
        h.until_stage("loading-tab result line cursor", |h| h.selection() == (7..7));
        h.until_stage("missing-path open failure notice", |h| {
            h.view.view(failed).is_some_and(|view| view.notice().contains("Open failed"))
        });
        assert!(h.view.activate(failed));
        assert!(h.view.editor().is_none(), "a real failed-open tab still has no editor");
        h.host.sync(&mut h.view, &mut h.keys);
        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        h.click(row.x + 2, row.y, 100, 20);
        assert_ne!(h.view.active_id(), failed, "painted Files mouse open also works without an editor");
        h.until_stage("failed-tab result line cursor", |h| h.selection() == (7..7));
        h.finish();
    }

    #[test]
    fn folder_r1_editor_arrival_invalidates_an_editorless_painted_origin() {
        let mut h = Harness::new("original");
        let tree = h.root.join("editor-arrival");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("hit.txt");
        let loading_path = h.root.join("loading.txt");
        std::fs::write(&path, "needle\n").unwrap();
        std::fs::write(&loading_path, "unrelated\n").unwrap();
        h.files(tree, "needle");
        let loading = h.view.open_path(loading_path).unwrap();
        assert!(h.view.editor().is_none());
        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        h.until(|h| h.view.editor().is_some());
        h.click(row.x + 2, row.y, 100, 20);
        assert_eq!(h.view.active_id(), loading, "editor arrival cannot validate the old editorless click");
        h.render(100, 20);
        let row = h.host.painted.as_ref().unwrap().rows[0].0;
        h.click(row.x + 2, row.y, 100, 20);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.finish();
    }

    #[test]
    fn folder_r1_files_open_while_replacement_editor_is_loaned_then_shutdown_drains_it() {
        use kwil_view_model::workspace_document::ResultKind;
        let mut h = Harness::new("one one");
        let tree = h.root.join("loaned-editor");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("hit.txt");
        std::fs::write(&path, "needle\n").unwrap();
        h.host.root_ready(&mut h.view, &mut h.keys, tree);
        replacement(&mut h, "one", "x");
        h.command("search.replaceAll");
        h.until(|h| h.view.search_replacement_pending());
        let loaned = h.view.active_id();
        assert!(h.view.editor().is_none());
        h.command("search.findInFiles");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectAll);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Text("needle"));
        // Hold only the one actual editor-return message, deterministically
        // exercising Files admission while the Workspace still owns a loan.
        let mut held = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while h.host.panel.count() != (1, true) {
            let message = h.rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            match message {
                Msg::DocumentReady
                    if h.document
                        .transport
                        .as_ref()
                        .unwrap()
                        .result_info()
                        .is_some_and(|info| info.kind == ResultKind::Replaced) =>
                {
                    let transport = h.document.transport.as_ref().unwrap();
                    let info = transport.result_info().unwrap();
                    assert!(held.replace(info).is_none(), "one bounded retained editor return");
                    let before = transport.status();
                    assert!(matches!(
                        h.document.transport.as_mut().unwrap().receive(&mut h.view, false),
                        Err(DocumentResultSettlementReason::ConsumerRefused)
                    ));
                    assert_eq!(h.document.transport.as_ref().unwrap().status(), before);
                }
                message => h.dispatch(message),
            }
        }
        assert_eq!(h.view.active_id(), loaned);
        assert!(h.view.editor().is_none());
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        assert_ne!(h.view.active_id(), loaned, "a loan in another tab cannot block Files open");
        if let Some(info) = held {
            assert_eq!(h.document.transport.as_ref().unwrap().result_info(), Some(info));
            h.document.transport.as_ref().unwrap().wake_ready();
        }
        // Production shutdown retains the queued return if it was not yet
        // delivered, drains the real loan and releases history before search.
        h.finish();
    }

    #[test]
    fn folder_dispatch_ignore_include_exclude_options_and_compact_modal() {
        let mut h = Harness::new("editor stays unchanged");
        let tree = h.root.join("tree");
        std::fs::create_dir_all(tree.join(".git")).unwrap();
        std::fs::write(tree.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(tree.join("ignored.txt"), "needle\n").unwrap();
        std::fs::write(tree.join("keep.txt"), "needle\nNEEDLE\nneedles\n").unwrap();
        std::fs::write(tree.join("skip.txt"), "needle\n").unwrap();
        std::fs::write(tree.join("keep.rs"), "needle\n").unwrap();
        h.files(tree.clone(), "needle");
        assert_eq!(h.host.panel.count(), (5, true), "gitignored hit is excluded");
        h.command("search.setInclude");
        assert_eq!(h.host.panel.field(), SearchField::Include);
        h.field(SearchField::Include, "*.txt");
        assert_eq!(h.host.panel.count(), (4, true), "include never overrides gitignore");
        h.command("search.setExclude");
        assert_eq!(h.host.panel.field(), SearchField::Exclude);
        h.field(SearchField::Exclude, "skip.txt");
        assert_eq!(h.host.panel.count(), (3, true));
        h.press(KeyCode::Char('c'), KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.count(), (2, true));
        h.press(KeyCode::Char('w'), KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.count(), (1, true));
        h.press(KeyCode::Char('r'), KeyModifiers::ALT);
        h.field(SearchField::Query, "n(eed)le");
        assert_eq!(h.host.panel.count(), (1, true));
        let frame = h.render(100, 20);
        let display: String = frame.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(display.contains("keep.txt:1"), "real results are drawn in the terminal card");
        assert!(display.contains("PgUp/Dn"));
        for (width, height) in [(0, 0), (1, 1), (8, 2), (12, 4), (24, 8), (60, 10)] {
            h.render(width, height);
            h.press(KeyCode::Delete, KeyModifiers::CONTROL);
            assert!(h.host.is_open());
            assert_eq!(h.bytes(), b"editor stays unchanged", "modal input must never fall through to the body");
        }
        h.command("search.replaceInFiles");
        h.settle();
        assert_eq!(h.host.panel.field(), SearchField::Replacement);
        assert!(!h.host.panel.folder_preview(), "opening replacement requires a new explicit preview");
        assert_eq!(std::fs::read(tree.join("keep.txt")).unwrap(), b"needle\nNEEDLE\nneedles\n");
        h.finish();
    }

    #[test]
    fn folder_count_over_256_revisits_disk_pages_and_keyboard_selects_without_opening() {
        let mut h = Harness::new("retain editor");
        let tree = h.root.join("pages");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("many.txt"), "needle\n".repeat(300)).unwrap();
        h.files(tree, "needle");
        assert_eq!(h.host.panel.count(), (300, true));
        assert!(h.host.panel.results().len() <= 32);
        // Streaming also flushes partial batches on its 100 ms cadence, so
        // the completed tail can start at e.g. 274 instead of a multiple of
        // 32. Keyboard pages step by 32 and saturate at zero: their round trip
        // must start on that deterministic grid, not a timing-dependent batch.
        let streamed_last = h.host.session.as_ref().unwrap().state().file_first;
        assert!(streamed_last >= 256);
        for _ in 0..streamed_last.div_ceil(32) {
            h.press(KeyCode::PageUp, KeyModifiers::NONE);
            h.settle();
            assert!(h.host.panel.results().len() <= 32);
            assert_eq!(h.host.panel.count(), (300, true));
        }
        assert_eq!(h.host.session.as_ref().unwrap().state().file_first, 0);
        assert!(h.host.panel.results()[0].label.contains("many.txt:1 "));
        let canonical_last = (300_u64 - 1) / 32 * 32;
        for _ in 0..canonical_last / 32 {
            h.press(KeyCode::PageDown, KeyModifiers::NONE);
            h.settle();
            assert!(h.host.panel.results().len() <= 32);
            assert_eq!(h.host.panel.count(), (300, true));
        }
        let last = h.host.session.as_ref().unwrap().state().file_first;
        assert_eq!(last, 288);
        assert!(h.host.panel.results()[0].label.contains("many.txt:289 "));
        assert!(h.host.panel.results().last().unwrap().label.contains("many.txt:300 "));
        assert!(last >= 256);
        let active = h.view.active_id();
        h.press(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(h.view.active_id(), active, "arrow only selects, Enter opens");
        assert_eq!(h.host.panel.selected(), 1);
        for _ in 0..last.div_ceil(32) {
            h.press(KeyCode::PageUp, KeyModifiers::NONE);
            h.settle();
            assert!(h.host.panel.results().len() <= 32);
            assert_eq!(h.host.panel.count(), (300, true));
        }
        assert_eq!(h.host.session.as_ref().unwrap().state().file_first, 0);
        assert!(h.host.panel.results()[0].label.contains("many.txt:1 "));
        for _ in 0..last.div_ceil(32) {
            h.press(KeyCode::PageDown, KeyModifiers::NONE);
            h.settle();
        }
        assert_eq!(h.host.session.as_ref().unwrap().state().file_first, last);
        assert!(h.host.panel.results()[0].label.contains("many.txt:289 "));
        assert!(h.host.panel.results().last().unwrap().label.contains("many.txt:300 "));
        assert_eq!(h.host.panel.count(), (300, true));
        let frame = h.render(80, 12);
        let display: String = frame.backend().buffer().content.iter().map(|cell| cell.symbol()).collect();
        assert!(display.contains("300 results"));
        assert_eq!(h.bytes(), b"retain editor");
        h.finish();
    }

    #[test]
    fn folder_utf16_result_opens_native_path_at_decoded_line_column_one_by_enter_and_mouse() {
        let mut h = Harness::new("original");
        let tree = h.root.join("utf16");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("日本語.txt");
        let text = "α😀 first\nneedle target\nlast\n";
        let encoded: Vec<u8> = [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&path, encoded).unwrap();
        h.files(tree, "needle");
        assert_eq!(h.host.panel.count(), (1, true));
        let original = h.view.active_id();
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.until(|h| h.selection() == (13..13));
        assert_ne!(h.view.active_id(), original);
        assert_eq!(h.selection(), 13..13, "original UTF-16 match byte ranges are never UTF-8 cursor offsets");
        assert!(h.host.is_open());
        assert_eq!(h.host.panel.count(), (1, true), "folder results remain after a tab changes");
        assert!(h.view.activate(original));
        h.host.sync(&mut h.view, &mut h.keys);
        h.render(100, 20);
        let area = card(Rect::new(0, 0, 100, 20), &h.host.panel).unwrap();
        let (_, first_y, _) = result_window(&h.host.panel, area);
        h.click(area.x + 2, area.y + first_y, 100, 20);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.until(|h| h.selection() == (13..13));
        assert_eq!(h.host.panel.count(), (1, true));
        h.finish();
    }

    #[test]
    fn folder_stale_query_tab_cursor_actions_are_rejected_but_new_tab_actions_work() {
        let mut h = Harness::new("original");
        let tree = h.root.join("stale");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join("hit.txt");
        std::fs::write(&path, "needle\n").unwrap();
        h.files(tree, "needle");
        let action = h.host.session.as_ref().unwrap().file_action(0, 0).unwrap();
        h.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 2, head: 2, desired_column: None }], 0)
            .unwrap();
        let original = h.view.active_id();
        h.host.action(&mut h.view, &mut h.keys, action);
        assert_eq!(h.view.active_id(), original);
        assert_eq!(h.selection(), 2..2);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::RowNext);
        let action = h.host.session.as_ref().unwrap().file_action(0, 0).unwrap();
        h.view.file_command("file.new").unwrap();
        let next = h.view.active_id();
        h.host.sync(&mut h.view, &mut h.keys);
        h.host.action(&mut h.view, &mut h.keys, action);
        assert_eq!(h.view.active_id(), next, "old user action cannot follow a tab change");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::RowNext);
        let action = h.host.session.as_ref().unwrap().file_action(0, 0).unwrap();
        h.query("missing");
        h.host.action(&mut h.view, &mut h.keys, action);
        assert_eq!(h.view.active_id(), next, "old key cannot act after the query changes");
        h.query("needle");
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        h.finish();
    }

    #[test]
    fn folder_cancel_and_bounded_shutdown_release_retained_replace_history() {
        let mut h = Harness::new("one one");
        replacement(&mut h, "one", "x");
        h.command("search.replaceAll");
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"x x");
        let tree = h.root.join("cancel");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("many.txt"), "needle\n".repeat(300)).unwrap();
        h.host.root_ready(&mut h.view, &mut h.keys, tree);
        h.command("search.findInFiles");
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectAll);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Text("needle"));
        let action_key = h.host.session.as_ref().unwrap().key();
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        assert!(!h.host.is_open());
        assert_ne!(h.host.session.as_ref().unwrap().key(), action_key);
        assert!(h.host.panel.results().is_empty());
        assert_eq!(h.bytes(), b"x x", "replacement history stays alive until actual production shutdown");
        h.finish(); // unchanged bounded shutdown drains loans, drops owners off UI, then retires search
    }

    #[test]
    fn folder_delayed_worker_root_and_explicit_root_field_restart_the_query() {
        let mut h = Harness::new("original");
        let tree = h.root.join("delayed");
        let other = h.root.join("other");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(tree.join("hit.txt"), "needle\n").unwrap();
        std::fs::write(other.join("more.txt"), "needle\nneedle\n").unwrap();
        h.command("search.findInFiles");
        h.query("needle");
        assert!(h.host.panel.status().contains("root"));
        h.host.root_ready(&mut h.view, &mut h.keys, tree);
        h.settle();
        assert_eq!(h.host.panel.count(), (1, true), "a query before PaletteRoot must resume on its worker event");
        h.field(SearchField::Root, other.to_str().unwrap());
        assert_eq!(h.host.panel.count(), (2, true), "an explicit root edit is an actual query input");
        h.render(24, 8);
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        assert!(!h.host.is_open());
        assert_eq!(h.bytes(), b"original");
        h.finish();
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn folder_lossy_native_root_and_result_display_never_replace_path_authority() {
        #[cfg(windows)]
        let native = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[b'n' as u16, 0xd800, b'x' as u16])
        };
        #[cfg(unix)]
        let native = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![b'n', 0xff, b'x'])
        };
        // Synthetic native paths exercise lossy-display guards even on APFS,
        // which cannot materialize the invalid UTF-8 filesystem component.
        let synthetic_root = std::env::temp_dir().join(&native);
        assert!(synthetic_root.to_str().is_none());
        let mut panel = SearchPanel::default();
        panel.set_root(synthetic_root).unwrap();
        panel.open(SearchMode::Files, &Settings::default().search).unwrap();
        panel.deferred_input(SearchInput::Focus(SearchField::Root)).unwrap();
        let displayed = panel.text(SearchField::Root).0.to_owned();
        for input in [SearchInput::Text("-changed"), SearchInput::Backspace, SearchInput::Delete] {
            assert!(panel.deferred_input(input).is_err(), "display text must not partially replace a native root");
            assert_eq!(panel.text(SearchField::Root).0, displayed);
        }
        panel.deferred_input(SearchInput::SelectAll).unwrap();
        #[cfg(windows)]
        let replacement = "C:/kwil-native-root-replacement";
        #[cfg(unix)]
        let replacement = "/kwil-native-root-replacement";
        panel.deferred_input(SearchInput::Text(replacement)).unwrap();
        assert_eq!(panel.text(SearchField::Root).0, replacement, "an explicit complete replacement remains available");

        #[cfg(target_os = "macos")]
        let filesystem_native = std::ffi::OsString::from("native-界-é");
        #[cfg(not(target_os = "macos"))]
        let filesystem_native = native;
        let mut h = Harness::new("original");
        let tree = h.root.join(&filesystem_native);
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join(filesystem_native);
        std::fs::write(&path, "needle\n").unwrap();
        h.files(tree, "needle");
        assert_eq!(h.host.panel.count(), (1, true));
        let action = h.host.session.as_ref().unwrap().file_action(0, 0).unwrap();
        assert!(matches!(&action, SearchAction::OpenFile { path: actual, .. } if actual == &path));
        h.render(40, 10); // Unicode/replacement characters are display only
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        h.until(|h| h.view.editor().is_some_and(|editor| editor.document().path() == Some(path.as_path())));
        assert_eq!(h.selection(), 0..0);
        h.finish();
    }

    #[test]
    fn real_dispatch_ctrl_f_incremental_count_navigation_highlights_and_close() {
        let original = "one\nfiller\nfiller\nfiller\nfiller\nfiller\none one";
        let mut h = Harness::new(original);
        h.ctrl('f');
        assert!(h.host.is_open());
        h.type_text("on");
        h.settle();
        assert_eq!(h.host.panel.count(), (3, true));
        h.type_text("e");
        h.settle();
        let frame = h.render(110, 14);
        let body = tabs::geometry(&h.view, 110, 14, h.settings.tabs.layout).body;
        assert_eq!(
            frame.backend().buffer()[(body.x as u16 + 8, body.y as u16 + 6)].bg,
            Color::Rgb(0x73, 0x59, 0x16),
            "published hits recolour editor cells below the card"
        );
        h.press(KeyCode::Enter, KeyModifiers::NONE);
        h.settle();
        assert_eq!(h.selection(), 0..3);
        h.press(KeyCode::F(3), KeyModifiers::NONE);
        h.settle();
        let second = original.rfind("one one").unwrap() as u64;
        assert_eq!(h.selection(), second..second + 3);
        h.press(KeyCode::F(3), KeyModifiers::SHIFT);
        h.settle();
        assert_eq!(h.selection(), 0..3);
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        assert!(!h.host.is_open());
        assert_eq!(h.bytes(), original.as_bytes());
        let frame = h.render(110, 14);
        assert_eq!(frame.backend().buffer()[(8, body.y as u16 + 6)].bg, Color::Reset);
        h.finish();
    }

    #[test]
    fn actual_query_options_selection_regex_errors_and_bracketed_text_destination() {
        let mut h = Harness::new("one ONE stone one");
        h.ctrl('f');
        h.query("one");
        assert_eq!(h.host.panel.count(), (4, true));
        h.press(KeyCode::Char('c'), KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.count(), (3, true));
        h.press(KeyCode::Char('w'), KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.count(), (2, true));
        h.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 0, head: 3, desired_column: None }], 0)
            .unwrap();
        h.press(KeyCode::Char('s'), KeyModifiers::ALT);
        h.settle();
        assert_eq!(h.host.panel.count(), (1, true));
        h.press(KeyCode::Char('r'), KeyModifiers::ALT);
        h.query("(");
        assert!(!h.host.panel.can_replace());
        assert!(h.host.panel.status().to_ascii_lowercase().contains("error"));
        let document = h.bytes();
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectAll);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Text("o(ne)"));
        h.settle();
        assert_eq!(h.bytes(), document, "paste targets the field, never the document");
        for (width, height) in [(0, 0), (8, 2), (12, 4), (80, 20)] {
            h.render(width, height);
        }
        h.finish();
    }

    fn replacement(h: &mut Harness, query: &str, replacement: &str) {
        h.ctrl('h');
        assert_eq!(h.host.panel.mode(), SearchMode::Replace);
        h.query(query);
        h.press(KeyCode::Tab, KeyModifiers::NONE);
        h.ctrl('a');
        h.type_text(replacement);
        assert!(!h.host.panel.is_pending());
    }

    #[test]
    fn actual_ctrl_h_capture_replace_all_completion_one_undo_redo_and_next_command() {
        let original = b"x1 x2 x3";
        let mut h = Harness::new(std::str::from_utf8(original).unwrap());
        replacement(&mut h, "x([0-9])", "y${1}$$");
        h.press(KeyCode::Char('r'), KeyModifiers::ALT);
        h.settle();
        assert!(h.host.panel.can_replace());
        h.press(KeyCode::Enter, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        h.until(|h| h.view.document_busy(h.view.active_id()));
        assert!(h.view.editor().is_none(), "actual Workspace worker admission loans the editor");
        assert!(!h.host.panel.can_replace());
        h.until(|h| !h.view.search_replacement_pending());
        assert!(h.view.editor().is_some(), "editor restored before panel completion acknowledgement");
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"y1$ y2$ y3$");
        assert!(h.host.panel.status().contains("Replacement complete"));
        h.press(KeyCode::Esc, KeyModifiers::NONE);
        h.ctrl('z');
        h.receipts();
        assert_eq!(h.bytes(), original, "replace all is exactly one undo step");
        h.ctrl('y');
        h.receipts();
        assert_eq!(h.bytes(), b"y1$ y2$ y3$");
        replacement(&mut h, "y", "z");
        h.press(KeyCode::Char('r'), KeyModifiers::ALT);
        h.settle();
        h.command("search.replaceNext");
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"z1$ y2$ y3$");
        h.finish();
    }

    #[test]
    fn replace_next_goes_on_behind_a_replacement_that_matches_again() {
        let mut h = Harness::new("one one one");
        h.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        replacement(&mut h, "one", "one1");
        h.settle();
        for expected in ["one1 one one", "one1 one1 one", "one1 one1 one1"] {
            h.command("search.replaceNext");
            h.settle();
            h.receipts();
            assert_eq!(h.bytes(), expected.as_bytes());
        }
        h.finish();
    }

    #[test]
    fn old_navigation_cannot_move_a_new_cursor_or_new_document() {
        let mut h = Harness::new("one two one");
        h.ctrl('f');
        h.query("one");
        h.press(KeyCode::F(3), KeyModifiers::NONE);
        h.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 4, head: 4, desired_column: None }], 0)
            .unwrap();
        h.settle();
        assert_eq!(h.selection(), 4..4, "cursor-only movement fences the delayed action");
        h.press(KeyCode::F(3), KeyModifiers::NONE);
        h.view.file_command("file.new").unwrap();
        let active = h.view.active_id();
        h.host.sync(&mut h.view, &mut h.keys);
        h.settle();
        assert_eq!(h.view.active_id(), active);
        assert_eq!(h.bytes(), b"");
        assert_eq!(h.selection(), 0..0);
        h.finish();
    }

    #[test]
    fn unrelated_settings_reload_cannot_revalidate_old_navigation_after_cursor_move() {
        let mut h = Harness::new("one two one");
        h.ctrl('f');
        h.query("one");
        h.press(KeyCode::F(3), KeyModifiers::NONE);
        h.view
            .editor_mut()
            .unwrap()
            .set_cursors(vec![kwil_view_model::Cursor { anchor: 4, head: 4, desired_column: None }], 0)
            .unwrap();
        h.settings.editor.tab_size = 8;
        h.host.settings(&mut h.view, &mut h.keys, &h.settings);
        h.settle();
        assert_eq!(h.selection(), 4..4, "an unrelated accepted reload must not restamp an old F3 origin");
        h.finish();
    }

    #[test]
    fn effective_bindings_tombstones_chords_and_vim_modes_survive_search() {
        for preset in [Preset::VsCode, Preset::NotepadPlusPlus, Preset::Vim] {
            let mut h = Harness::new("one ONE");
            h.settings.keymap = preset;
            h.keys = KeymapEngine::new(preset, &[]).unwrap();
            h.ctrl('f');
            h.query("one");
            let mode = h.keys.mode();
            h.keys = KeymapEngine::new(
                preset,
                &[
                    binding("f3", "", None),
                    binding("ctrl+k ctrl+s", "search.toggleCase", Some(Context::Palette)),
                    binding("alt+w", "", Some(Context::Palette)),
                ],
            )
            .unwrap();
            h.host.panel.enter_context(&mut h.keys);
            let key = h.host.session.as_ref().unwrap().key();
            h.press(KeyCode::F(3), KeyModifiers::NONE);
            assert_eq!(h.host.session.as_ref().unwrap().key(), key);
            h.press(KeyCode::Char('w'), KeyModifiers::ALT);
            assert!(!h.host.panel.options().whole_word);
            h.ctrl('k');
            h.ctrl('s');
            h.settle();
            assert!(h.host.panel.options().case_sensitive);
            h.press(KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(h.keys.mode(), mode);
            h.keys = KeymapEngine::new(preset, &[binding("ctrl+f", "", None)]).unwrap();
            h.ctrl('f');
            assert!(!h.host.is_open());
            assert_eq!(h.bytes(), b"one ONE");
            h.finish();
        }
    }

    #[test]
    fn replacement_completion_does_not_acknowledge_a_new_query_and_shutdown_drains_loans() {
        let mut h = Harness::new("one one");
        replacement(&mut h, "one", "x");
        h.command("search.replaceAll");
        h.until(|h| h.view.search_replacement_pending());
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Focus(SearchField::Query));
        h.host.input(&mut h.view, &mut h.keys, SearchInput::SelectAll);
        h.host.input(&mut h.view, &mut h.keys, SearchInput::Text("new query"));
        h.until(|h| !h.view.search_replacement_pending());
        h.settle();
        assert_eq!(h.bytes(), b"x x");
        assert_eq!(h.host.panel.text(SearchField::Query).0, "new query");
        assert!(!h.host.panel.status().contains("Replacement complete"));
        h.receipts();
        replacement(&mut h, "x", "again");
        h.command("search.replaceAll");
        h.until(|h| h.view.search_replacement_pending());
        h.finish(); // production shutdown drains the admitted editor loan
    }

    #[test]
    fn actual_replacement_history_pin_requires_document_release_before_search_retirement() {
        let mut h = Harness::new("one one");
        replacement(&mut h, "one", "x");
        h.command("search.replaceAll");
        h.settle();
        h.receipts();
        assert_eq!(h.bytes(), b"x x");
        assert!(!h.view.search_replacement_pending());
        let Harness { mut host, view, rx, document, root, .. } = h;
        let binding = host.source_release_binding();
        let worker = host.take_shutdown_worker().unwrap().expect("actual search worker");
        // Replace-all is spooled even for this small fixture. The real
        // Workspace undo/receipt recipe pins its iterator: zero-time close
        // cannot acknowledge retirement while the document still owns it.
        let pinned =
            worker.shutdown_bounded(Duration::ZERO).expect_err("actual replacement history must pin search retirement");
        let ticket = crate::ShutdownTicket {
            content: crate::content_ui::Host::default(),
            document: Some(document),
            highlighting: None,
            search_binding: Some(binding),
            search_release_refusal: None,
            terminal_panic: None,
            wrap: None,
            view: Some(view),
            search: Some(host),
            worker: Some(pinned.into_worker()),
            rx: Some(rx),
            stopped: None,
            document_started: false,
            terminal_failure: None,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let ticket = std::thread::spawn(move || {
            test_support::expect_cleanup(test_support::finish_bounded_ticket_off_ui(ticket, deadline))
        })
        .join()
        .unwrap();
        assert!(ticket.view.is_none());
        assert!(ticket.rx.is_none());
        assert!(ticket.worker.is_none());
        assert!(
            ticket.document.as_ref().unwrap().settled,
            "successful document Stopped and actual join are still required"
        );
        assert!(ticket.terminal_failure.is_none());
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(root.file_name().unwrap().to_string_lossy().starts_with("kwil-tui-search-"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deferred_find_retains_bounded_query_until_worker_and_file_prompt_wins() {
        let mut view = Workspace::new(View::new(None)).unwrap();
        let mut host = SearchHost::default();
        let settings = Settings::default();
        let mut keys = KeymapEngine::new(settings.keymap, &[]).unwrap();
        let intent = key(
            &mut host,
            &mut view,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &mut keys,
            &settings,
            Duration::ZERO,
        );
        resolve(&mut host, &mut view, &mut keys, &settings, intent);
        assert!(host.is_open());
        host.input(&mut view, &mut keys, SearchInput::Text("needle"));
        assert_eq!(host.panel.text(SearchField::Query).0, "needle");
        let query = host.panel.text(SearchField::Query).0.to_owned();
        assert!(
            host.panel
                .deferred_input(SearchInput::Text(&"x".repeat(kwil_view_model::search_session::INPUT_BYTES)))
                .is_err()
        );
        assert_eq!(host.panel.text(SearchField::Query).0, query, "oversized input is transactional");
        let (tx, rx) = mpsc::channel();
        host.start(&mut view, &mut keys, move || {
            let _ = tx.send(());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.panel.is_pending() {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            host.ready(&mut view, &mut keys);
        }
        host.close(&mut view, &mut keys);
        view.file_command("file.open").unwrap();
        let VimResult::Command(call) = keys.invoke_named("search.find") else { panic!("registered find") };
        host.command(&mut view, &mut keys, &settings, call);
        assert!(view.file_prompt().is_some());
        assert!(!host.is_open(), "search cannot replace a live native-path prompt");
        let deadline = Instant::now() + Duration::from_secs(5);
        std::thread::spawn(move || {
            host.shutdown(deadline).unwrap();
            drop(view);
        })
        .join()
        .unwrap();
    }
}
