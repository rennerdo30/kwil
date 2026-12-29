//! KW-21 live GUI adapter for decision 0003. SOURCE ONLY; not execution proof.
//!
//! Document delivery uses the sealed bounded Workspace transport. No source-bearing
//! completion or exceptional document slot belongs to this adapter.

use super::*;
use crate::canvas::Canvas;
use kwil_core_commands::theme::{Theme as UiTheme, UiRole};
use kwil_view_model::{
    ChargedDamage,
    visual_rows::{
        AllocationBudget, AtomKind, BodyOwner, CaretAffinity, LayoutGeometry, LayoutKey, LayoutPage, MAX_COLUMNS,
        MAX_ROWS, PaintAtom, SourcePoint, TopAnchor, VisualCursor, VisualMotion, VisualPoint, WrapError, WrapResult,
    },
    workspace_wrap::{
        WorkspaceWrap, WorkspaceWrapResultCell, WorkspaceWrapSettlementState, WorkspaceWrapSettlementTicket,
    },
    wrap_host::{
        WrapHost, WrapHostAvailability, WrapHostContext, WrapHostDrainFailure, WrapHostInputError, WrapHostSync,
    },
    wrap_session::{CancelReason, MutationGate, SLOW_PAGE},
};
#[cfg(test)]
use kwil_view_model::{
    visual_rows::WrapSource,
    wrap_host::{WrapHostSettlementTicket, WrapHostSourceOwner, WrapHostSourceRefusal},
};
use std::collections::VecDeque;
use std::ops::{ControlFlow as Flow, Range};
#[cfg(test)]
use std::sync::Arc;

pub(super) struct Host {
    budget: AllocationBudget,
    shared: Option<WrapHost>,
    workspace: Option<WorkspaceWrap>,
    result_cell: Option<WorkspaceWrapResultCell>,
    settlement: Option<WorkspaceWrapSettlementTicket>,
    context: Option<WrapHostContext>,
    workspace_epoch: u64,
    stopping: bool,
    font: Option<font::UiFont>,
    font_key: Option<(u64, u64, u32)>,
    // Do not detach the charged cursor-damage allocation while rows are queued.
    cursor_damage: Option<ChargedDamage>,
    exception: Exception,
    deferred_wake: bool,
    /// Input that needs the next page, in its order.
    waiting: VecDeque<Waiting>,
    /// The tab the waiting input is for.
    waiting_for: (u64, u64),
    /// The page takes long or failed, so the frame no longer waits for it.
    slow: bool,
    /// Since when frames wait for the next page.
    held: Option<std::time::Instant>,
    /// The document that is shown without word wrap, as no page of it can be
    /// built in this window.
    unwrapped: Option<u64>,
    /// The document, window size and font whose rows are in the body pixels.
    painted: Option<LayoutKey>,
    #[cfg(test)]
    manual_injection: bool,
}
/// The text is laid out again after every edit. What comes before that page is
/// ready is carried out on it, never lost and never on the wrong place.
enum Waiting {
    Press((usize, usize), winit::keyboard::ModifiersState),
    Release((usize, usize)),
    Edit(input::Action),
}
const MAX_WAITING: usize = 256;
/// Everything but the state of the text: the same rows, unless it was edited.
fn window_key(key: LayoutKey) -> LayoutKey {
    let source = kwil_view_model::visual_rows::SourceIdentity { revision: 0, ..key.source };
    LayoutKey { source, input_epoch: 0, layout_generation: 0, body_generation: 0, ..key }
}
impl Default for Host {
    fn default() -> Self {
        Self::with_budget(AllocationBudget::default())
    }
}

/// Exact layout drain failure. Document refusals remain in the single sealed
/// transport slot, and never enter a frontend source-bearing exception cell.
#[derive(Default)]
struct Exception {
    drain: Option<WrapHostDrainFailure>,
}

/// ROOT moves this complete bundle into its existing off-UI settlement owner.
#[must_use = "settle the ticket and exceptional owners before document cleanup"]
#[cfg(test)]
pub(super) struct Stop {
    pub ticket: WrapHostSettlementTicket,
    pub failure: Option<WrapHostDrainFailure>,
    pub cursor_damage: Option<ChargedDamage>,
}

/// A borrow of the existing prepared cache, split from other App fields so the
/// normal retained-body renderer keeps its copy/composite/presentation seam.
pub(super) struct Paint<'a> {
    page: Option<&'a LayoutPage>,
    cursors: &'a [VisualCursor],
    font: Option<&'a mut font::UiFont>,
}
impl Host {
    pub(super) fn document_shutdown_ready(&self) -> bool {
        self.shared.is_none() && self.workspace.is_none() && self.settlement.is_none() && self.exception.drain.is_none()
    }
    pub(super) fn with_budget(budget: AllocationBudget) -> Self {
        Self {
            budget,
            shared: None,
            workspace: None,
            result_cell: None,
            settlement: None,
            context: None,
            workspace_epoch: 0,
            stopping: false,
            font: None,
            font_key: None,
            cursor_damage: None,
            exception: Exception::default(),
            deferred_wake: false,
            waiting: VecDeque::new(),
            waiting_for: (0, 0),
            slow: false,
            held: None,
            unwrapped: None,
            painted: None,
            #[cfg(test)]
            manual_injection: false,
        }
    }
    pub(super) fn budget(&self) -> &AllocationBudget {
        &self.budget
    }
    pub(super) fn context_for_paint(&self) -> Option<WrapHostContext> {
        self.context
    }
    pub(super) fn paint(&mut self, key: Option<LayoutKey>) -> Paint<'_> {
        let page = self.shared.as_ref().and_then(WrapHost::page).filter(|page| Some(page.key) == key);
        let cursors = self.shared.as_ref().filter(|_| page.is_some()).and_then(WrapHost::visual_cursors).unwrap_or(&[]);
        Paint { page, cursors, font: self.font.as_mut().map(font::UiFont::monospace) }
    }
}
impl Paint<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn row(
        &mut self,
        pixels: &mut [u32],
        stride: usize,
        row: usize,
        editor_font: &mut Font,
        theme: &UiTheme,
        spans: &[&kwil_view_model::highlighting::Span],
        hits: impl Iterator<Item = Range<u64>>,
        gutter_cols: usize,
        pad_left: usize,
        caret_w: usize,
        caret_ins: usize,
        active_line: Option<u64>,
        show_whitespace: bool,
        aid: aids_ui::Aid<'_>,
    ) {
        paint_row(
            pixels,
            stride,
            row,
            editor_font.cw,
            editor_font.ch,
            self.page,
            self.font.as_deref_mut(),
            Some(editor_font),
            theme,
            self.cursors,
            spans,
            hits,
            gutter_cols,
            pad_left,
            caret_w,
            caret_ins,
            active_line,
            show_whitespace,
            aid,
        );
    }

    /// The logical line a row belongs to.
    pub(super) fn line(&self, row: usize) -> Option<u64> {
        self.page?.rows().get(row).map(|row| row.logical_line)
    }
}

impl App {
    /// Accepted exit owns body input, but the explicit retry command remains
    /// reachable through its configured chord.
    /// No editing command escapes this gate, even while a receipt is pending.
    pub(super) fn wrap_shutdown_key(&mut self, event: &HostKey<'_>) -> bool {
        if !self.wrap.stopping {
            return false;
        }
        if let Some(chord) = input::chord(&event.logical_key, self.mods) {
            if self.keys.is_none() {
                self.keys =
                    kwil_core_commands::keymap::KeymapEngine::new(self.settings.keymap, &self.settings.bindings).ok();
            }
            if let Some(keys) = &mut self.keys {
                keys.set_context(kwil_core_commands::Context::Editor);
                if let kwil_core_commands::vim::VimResult::Command(call) = keys.feed_with_selection(chord)
                    && call.id == "view.retryWrap"
                {
                    self.wrap_command(call.id, 1, false);
                }
            }
        }
        true
    }

    pub(super) fn wrap_highlights_ready(&mut self) -> Option<Damage> {
        if !self.wrap_owns_text() && !self.view.wrap_input_blocked() {
            return None;
        }
        self.wrap_sync_live();
        let language = self.wrap_language();
        let live = self.wrap_live();
        let page = self.wrap.shared.as_ref().filter(|_| live).and_then(WrapHost::page);
        let rows = match (&mut self.highlighting, page, self.wrap.context) {
            (Some(host), Some(page), Some(context)) => host.worker_ready_prepared(&self.view, page, context),
            // The next page asks for its own colours.
            (Some(_), None, Some(_)) => Vec::new(),
            (Some(host), _, _) => {
                host.suspend_prepared();
                Vec::new()
            }
            _ => Vec::new(),
        };
        // The status bar names the language, which is known with the first result.
        let status = language != self.wrap_language();
        Some(Damage { rows, status, ..Default::default() })
    }
    fn wrap_language(&self) -> Option<&'static str> {
        self.highlighting.as_ref().map(|host| host.language_status(&self.view).label())
    }
    pub(super) fn wrap_command(&mut self, id: &str, count: u32, extend: bool) -> bool {
        if id == "view.retryWrap" {
            if !self.wrap_retry_shutdown() {
                if let Err(error) = self.wrap_retry() {
                    self.wrap_notice(format!("Couldn't wrap the text: {error}"));
                }
                self.wrap_lend_source();
            }
            return true;
        }
        self.wrap_sync_live();
        if self.wrap_navigate(id, count, extend) {
            return true;
        }
        if ((id.starts_with("edit.") && id != "edit.copy")
            || id.starts_with("motion.")
            || id.starts_with("selection.")
            || id == "navigation.goToLine"
            || id.starts_with("search.replace"))
            && !self.wrap_mutation_allowed()
        {
            return true;
        }
        false
    }

    pub(super) fn wrap_vim_command(&mut self, call: &kwil_core_commands::vim::Invocation) -> bool {
        self.wrap_sync_live();
        if let Some(motion) = call.visual_motion() {
            if self.wrap_owns_text() {
                let extend = matches!(&call.argument, kwil_core_commands::vim::Argument::VisualMotion { extend: true });
                return self.wrap_navigate(motion.id(), call.count, extend);
            }
            return false;
        }
        if call.motion.is_none() && matches!(call.id, "motion.pageUp" | "motion.pageDown") {
            let extend = self.keys.as_ref().is_some_and(|keys| {
                matches!(keys.mode(), kwil_core_commands::Mode::Visual | kwil_core_commands::Mode::VisualLine)
            });
            return self.wrap_command(call.id, call.count, extend);
        }
        !self.wrap_mutation_allowed()
    }

    pub(super) fn wrap_model_damage(&self, damage: Damage) -> Damage {
        if self.wrap_owns_text() { Damage { status: damage.status, ..Default::default() } } else { damage }
    }

    pub(super) fn wrap_update_highlights(&mut self) {
        let prepared = self.wrap_owns_text() || self.view.wrap_input_blocked();
        let live = self.wrap_live();
        let context = self.wrap.context;
        let page = self.wrap.shared.as_ref().filter(|_| live).and_then(WrapHost::page);
        let ordinary =
            !self.view.hex_active() && !self.logs.owns_body() && self.markdown_mode() != markdown_ui::Mode::Preview;
        let mut failure = None;
        if let Some(highlighting) = &mut self.highlighting {
            if prepared {
                if let (Some(page), Some(context)) = (page, context) {
                    highlighting.update_prepared(&self.view, page, context);
                } else if !self.wrap.shared.as_ref().is_some_and(WrapHost::keeps_rows) {
                    // Otherwise the rows on screen keep their colours.
                    highlighting.suspend_prepared();
                }
            } else if ordinary {
                highlighting.update(&self.view);
            } else {
                highlighting.suspend_prepared();
            }
            if prepared {
                failure = highlighting.prepared_error().map(ToString::to_string);
            }
        }
        if let Some(error) = failure {
            let notice = format!("No syntax colours for this view: {error}");
            if self.view.notice() != notice {
                self.wrap_notice(notice);
            }
        }
    }

    pub(super) fn wrap_status(&self) -> (String, Vec<chrome::Segment>) {
        let position = self.wrap_page().and_then(|page| {
            let cursor = self.view.editor()?.primary_cursor();
            let host = self.wrap.shared.as_ref()?;
            let visual = host.visual_cursors()?.get(host.primary_index()?)?;
            let point = page.source_to_screen(cursor.head, visual.head_affinity)?;
            Some((page.rows().get(point.row)?.logical_line, page.logical_column(point)))
        });
        let (notice, mut segments) = chrome::status_at(&self.view, self.zoom.percent(), position);
        if self.view.wrap_settlement_state() == WorkspaceWrapSettlementState::Failed
            || self.wrap.shared.as_ref().is_some_and(|host| host.mutation_gate() == MutationGate::RefusedFailed)
        {
            segments.push(chrome::Segment {
                text: "Retry wrapping".into(),
                command: Some("view.retryWrap"),
                warn: true,
            });
        }
        (notice, segments)
    }
    /// Refresh the shared scalar fence before dispatch. Source ownership and
    /// refusals stay in WorkspaceWrap; the GUI never retains another Arc.
    pub(super) fn wrap_sync_live(&mut self) {
        // Only the explicit WorkerOnly-source fixture sets this. Production
        // and the live key/configured-font controls use the normal manager.
        #[cfg(test)]
        if self.wrap.manual_injection {
            return;
        }
        if !self.settings.editor.word_wrap {
            self.wrap.unwrapped = None;
        }
        let policy = if self.wrap_owns_text() || self.view.wrap_input_blocked() {
            kwil_view_model::ViewBodyPolicy::Prepared
        } else {
            kwil_view_model::ViewBodyPolicy::LogicalLines
        };
        if self.view.body_policy() != policy {
            let damage = self.view.set_body_policy(policy);
            self.wrap_queue_damage(damage);
        }
        if self.pending_resize.is_some() {
            return;
        }
        if self.wrap_delivery_blocked() {
            return;
        }
        if self.wrap.stopping || self.view.wrap_input_blocked() {
            self.wrap_submit_shutdown();
            return;
        }
        if self.wrap.shared.is_none() && !self.settings.editor.word_wrap {
            return;
        }
        if self.wrap.shared.is_none() {
            let proxy = self.proxy.clone();
            match WrapHost::with_budget(self.wrap.budget.clone(), move || {
                let _ = proxy.send_event(UserEvent::WrapReady);
            }) {
                Ok(host) => self.wrap.shared = Some(host),
                Err(error) => return self.wrap_failed(&error),
            }
        }
        if self.wrap.workspace.is_none() {
            if self.wrap.result_cell.is_none() {
                match WorkspaceWrapResultCell::new(self.wrap.shared.as_ref().expect("created host")) {
                    Ok(cell) => self.wrap.result_cell = Some(cell),
                    Err(error) => return self.wrap_failed(&error),
                }
            }
            match WorkspaceWrap::new(&mut self.view, self.wrap.shared.as_ref().expect("created host")) {
                Ok(owner) => self.wrap.workspace = Some(owner),
                Err(error) => return self.wrap_failed(&error),
            }
        }
        let geometry = match self.wrap_geometry(LayoutGeometry::default()) {
            Ok(geometry) => geometry,
            Err(error) => return self.wrap_failed(&error),
        };
        let body = self.wrap_body_owner();
        let context =
            self.wrap.workspace.as_mut().expect("registered owner").prepare_context(&self.view, geometry, body);
        match context.and_then(|context| self.wrap_sync(context)) {
            Ok(_) => self.wrap_again(),
            Err(WrapError::Busy) => {} // fixed worker capacity wake owns retry
            Err(error) => self.wrap_failed(&error),
        }
    }

    /// Without a page there is nothing to show in wrapped rows.
    fn wrap_failed(&mut self, error: &WrapError) {
        if matches!(error, WrapError::Stale | WrapError::Cancelled) || self.wrap_page().is_some() {
            self.wrap_notice(format!("Couldn't wrap the text: {error}"));
        } else {
            self.wrap_show_unwrapped(error);
        }
    }
    /// The text stays readable and editable: it appears without word wrap until
    /// a page of it can be built.
    fn wrap_show_unwrapped(&mut self, error: &WrapError) {
        let wrapped = self.wrap_owns_text() && self.view.editor().is_some();
        if wrapped {
            let rows = self.wrap.shared.as_ref().and_then(WrapHost::on_screen);
            let line = rows.and_then(|shown| shown.page.rows().first()).map(|row| row.logical_line);
            self.wrap.unwrapped = Some(self.view.active_id().0);
            (self.wrap.slow, self.wrap.held) = (false, None);
            // It waited behind a click or a step on rows that do not come.
            self.wrap.waiting.clear();
            let damage = self.view.show_unwrapped(line);
            self.wrap_queue_damage(damage);
        }
        if wrapped || self.view.notice() == WRAPPING {
            self.wrap_notice(format!("Shown without word wrap: {error}"));
        }
    }
    fn wrap_unwrapped(&self) -> bool {
        self.wrap.unwrapped == Some(self.view.active_id().0)
    }
    /// Back to wrapped rows as soon as there is a page.
    fn wrap_again(&mut self) {
        if self.wrap_unwrapped() && self.wrap_page().is_some() {
            self.wrap.unwrapped = None;
            let damage = self.view.set_body_policy(kwil_view_model::ViewBodyPolicy::Prepared);
            self.wrap_queue_damage(damage);
        }
    }

    pub(super) fn wrap_lend_source(&mut self) {
        if self.view.wrap_input_blocked() || self.wrap_delivery_blocked() {
            return;
        }
        let (Some(owner), Some(host), Some(context)) =
            (&mut self.wrap.workspace, &mut self.wrap.shared, self.wrap.context)
        else {
            return;
        };
        if owner.failed() {
            return;
        }
        match owner.lend_source(&self.view, context, host) {
            Ok(()) | Err(WrapError::Busy) => {}
            Err(error) => self.wrap_failed(&error),
        }
    }

    /// Called only once the existing close/save/dialog dispatcher accepts exit.
    /// Submission goes through the document worker while its event loop lives.
    pub(super) fn wrap_shutdown_ready(&mut self) -> bool {
        if self.wrap_delivery_blocked() {
            return false;
        }
        self.wrap.stopping = true;
        self.document.deadline.get_or_insert_with(|| std::time::Instant::now() + std::time::Duration::from_secs(35));
        if self.view.wrap_cleanup_ready() {
            return true;
        }
        self.view.begin_wrap_shutdown();
        if !self.view.wrap_shutdown_can_submit() {
            return false;
        }
        if self.wrap.settlement.is_none() && self.wrap.workspace.is_some() && self.wrap.shared.is_some() {
            let owner = self.wrap.workspace.take().expect("registered owner");
            let host = self.wrap.shared.take().expect("paired host");
            match owner.stop(host) {
                Flow::Continue(ticket) => self.wrap.settlement = Some(ticket),
                Flow::Break((owner, host)) => {
                    self.wrap.workspace = Some(owner);
                    self.wrap.shared = Some(host);
                    self.wrap_notice("Couldn't turn word wrap off. Close and reopen the file".into());
                    return false;
                }
            }
        }
        self.wrap_submit_shutdown();
        false
    }

    fn wrap_submit_shutdown(&mut self) {
        let timeout = self.document.deadline.map_or(std::time::Duration::from_secs(5), |deadline| {
            deadline.saturating_duration_since(std::time::Instant::now()).min(std::time::Duration::from_secs(5))
        });
        if let Some(ticket) = self.wrap.settlement.take()
            && let Flow::Break(ticket) = self.view.submit_wrap_settlement(ticket, timeout)
        {
            self.wrap.settlement = Some(ticket);
        }
    }

    pub(super) fn wrap_document_settled(&mut self) {
        if self.view.wrap_cleanup_ready() {
            self.wrap.cursor_damage = None;
        }
    }
    pub(super) fn wrap_retry_shutdown(&mut self) -> bool {
        if let Some(status) = self.document.live.transport.as_ref().map(|transport| transport.status())
            && status.failure.is_some()
            && !status.retry_pending
            && !status.retry_acknowledgement_required
        {
            self.document.live.wrap_retry = None;
        }
        if self.document.live.transport.as_ref().is_some_and(|transport| {
            matches!(
                transport.status().failure,
                Some(
                    kwil_view_model::document_worker::DocumentResultSettlementReason::WrapSettlementFailed
                        | kwil_view_model::document_worker::DocumentResultSettlementReason::WrapThreadExitPending
                        | kwil_view_model::document_worker::DocumentResultSettlementReason::WrapNativeExit(_)
                )
            )
        }) {
            if self.document.live.wrap_retry.is_none() && self.document.live.wrap_retry_refusal.is_none() {
                let timeout = self.document.deadline.map_or(std::time::Duration::from_secs(5), |deadline| {
                    deadline.saturating_duration_since(std::time::Instant::now()).min(std::time::Duration::from_secs(5))
                });
                match self.document.live.transport.as_mut().unwrap().request_wrap_retry(timeout) {
                    Ok(token) => self.document.live.wrap_retry = Some(token),
                    Err(reason) => self.wrap_notice(format!("Couldn't turn word wrap off: {reason:?}")),
                }
            }
            return true;
        }
        if self.view.wrap_settlement_state() != WorkspaceWrapSettlementState::Failed {
            return false;
        }
        if let Err(error) = self.view.retry_wrap_settlement(std::time::Duration::from_secs(5)) {
            self.wrap_notice(format!("Couldn't turn word wrap off: {error}"));
        }
        true
    }

    pub(super) fn wrap_delivery_blocked(&self) -> bool {
        self.wrap.exception.drain.is_some()
            || self.wrap.result_cell.as_ref().is_some_and(WorkspaceWrapResultCell::is_occupied)
    }

    fn wrap_body_owner(&self) -> BodyOwner {
        if self.view.hex_active() || self.binary_blocks_paint() {
            BodyOwner::Raw
        } else if self.markdown_mode() == markdown_ui::Mode::Preview && !self.large_markdown_preview() {
            BodyOwner::MarkdownPreview
        } else if self.logs.owns_body() {
            BodyOwner::LogProjection
        } else if self.view.editor().is_none() {
            BodyOwner::EditorLoan
        } else {
            BodyOwner::Text
        }
    }

    /// Uses the text side of Markdown split and the log panel's real inset.
    pub(super) fn wrap_geometry(&self, mut geometry: LayoutGeometry) -> WrapResult<LayoutGeometry> {
        let columns = self.columns() as usize;
        let rows = self.text_rows();
        if columns > MAX_COLUMNS || rows > MAX_ROWS {
            return Err(WrapError::Admission("GUI wrap geometry exceeds admitted extent"));
        }
        geometry.columns = columns as u16;
        geometry.rows = rows as u16;
        geometry.tab_size = u16::from(self.settings.editor.tab_size);
        geometry.font_generation = self.font.as_ref().map_or(0, |font| font.generation);
        geometry.validate()?;
        Ok(geometry)
    }

    pub(super) fn wrap_sync(&mut self, mut context: WrapHostContext) -> WrapResult<WrapHostSync> {
        context.enabled &= self.settings.editor.word_wrap;
        let body = self.wrap_body_owner();
        if body != BodyOwner::Text {
            context.key.body = body;
        }
        context.key.geometry = match self.wrap_geometry(context.key.geometry) {
            Ok(geometry) => geometry,
            Err(error) => {
                if let Some(host) = &mut self.wrap.shared {
                    host.cancel(CancelReason::GeometryChanged);
                }
                self.wrap.context = None;
                self.wheel.clear();
                self.wrap_notice(format!("Couldn't wrap the text: {error}"));
                return Err(error);
            }
        };
        let window = window_key(context.key);
        let changed = self.wrap.context.is_none_or(|old| {
            (old.enabled, old.path_generation, window_key(old.key))
                != (context.enabled, context.path_generation, window)
        });
        // Hide the previous page even if retirement makes sync temporarily Busy.
        self.wrap.context = Some(context);
        self.wrap.workspace_epoch = self.view.input_epoch();
        if self.wrap.shared.is_none()
            && (!context.enabled || context.key.body != BodyOwner::Text || context.key.geometry.is_empty())
        {
            let availability = if !context.enabled {
                WrapHostAvailability::Disabled
            } else if context.key.body != BodyOwner::Text {
                WrapHostAvailability::BodyOwned(context.key.body)
            } else {
                WrapHostAvailability::EmptyGeometry
            };
            return Ok(WrapHostSync { availability, cancelled: None, needs_source: false });
        }
        if self.wrap.shared.is_none() {
            let proxy = self.proxy.clone();
            self.wrap.shared = Some(WrapHost::with_budget(self.wrap.budget.clone(), move || {
                let _ = proxy.send_event(UserEvent::WrapReady);
            })?);
        }
        if changed {
            self.wheel.clear();
            self.horizontal = 0;
        }
        let host = self.wrap.shared.as_mut().expect("created host");
        let had_page = host.page().is_some() || host.keeps_rows();
        let result = host.sync(self.view.editor(), context);
        let hidden = host.page().is_none() && !host.keeps_rows();
        if changed || hidden && had_page {
            host.take_changed();
            self.wrap_queue_damage(Damage {
                rows: (0..usize::from(context.key.geometry.rows)).collect(),
                status: true,
                ..Default::default()
            });
        } else {
            self.wrap_queue_changed();
        }
        let sync = result?;
        if sync.cancelled.is_some_and(|cancelled| cancelled.records != 0) {
            self.wrap_notice("The text changed; press the key again".into());
        }
        Ok(sync)
    }

    /// Rows whose cursors changed without a new page.
    fn wrap_queue_changed(&mut self) {
        if let Some(damage) = self.wrap.shared.as_mut().and_then(WrapHost::take_changed) {
            self.wrap_queue_damage(Damage {
                rows: damage.changed_rows().collect(),
                status: true,
                ..Default::default()
            });
        }
    }

    /// Cheap last-moment fence, including unsynchronized body/tab/revision changes.
    fn wrap_live(&self) -> bool {
        let Some(context) = self.wrap.context.filter(|context| context.enabled) else {
            return false;
        };
        let Some(editor) = self.view.editor() else {
            return false;
        };
        let source = editor.document().hex_source(self.view.active_id().0);
        let cursors_match = self.wrap.shared.as_ref().is_some_and(|host| {
            host.primary_index() == Some(editor.primary_index())
                && host.visual_cursors().is_some_and(|cursors| {
                    cursors.len() == editor.cursors().len()
                        && cursors
                            .iter()
                            .zip(editor.cursors())
                            .all(|(visual, actual)| visual.anchor == actual.anchor && visual.head == actual.head)
                })
        });
        !self.wrap_delivery_blocked()
            && self
                .wrap
                .workspace
                .as_ref()
                .is_none_or(|owner| !owner.failed() && owner.context_is_current(&self.view, context))
            && !self.view.wrap_input_blocked()
            && cursors_match
            && self.settings.editor.word_wrap
            && self.wrap_body_owner() == BodyOwner::Text
            && context.key.body == BodyOwner::Text
            && source.document == context.key.source.document_id
            && source.epoch == context.key.source.source_epoch
            && source.revision == context.key.source.revision
            && self.view.input_epoch() == self.wrap.workspace_epoch
            && (self.wrap.workspace.is_none()
                || editor.external_cursor_generation().is_ok_and(|generation| generation == context.cursor_generation))
            && self.wrap_geometry(context.key.geometry).is_ok_and(|geometry| geometry == context.key.geometry)
    }

    pub(super) fn wrap_owns_text(&self) -> bool {
        self.settings.editor.word_wrap
            && !self.wrap_unwrapped()
            && matches!(self.wrap_body_owner(), BodyOwner::Text | BodyOwner::EditorLoan)
            && (self.view.editor().is_some() || self.view.body_policy() == kwil_view_model::ViewBodyPolicy::Prepared)
    }

    pub(super) fn wrap_page(&self) -> Option<&LayoutPage> {
        self.wrap_live().then_some(())?;
        let page = self.wrap.shared.as_ref()?.page()?;
        (Some(page.key) == self.wrap.context.map(|context| context.key)).then_some(page)
    }

    /// Refusal returns the complete original source/request to ROOT. No cache.
    #[cfg(test)]
    pub(super) fn wrap_drive(&mut self, source: Arc<dyn WrapSource>) -> Flow<WrapHostSourceRefusal, ()> {
        if !self.wrap_live() {
            return Flow::Break(WrapHostSourceRefusal {
                owner: WrapHostSourceOwner::from_source(source),
                error: WrapError::Stale,
            });
        }
        self.wrap.shared.as_mut().expect("live host").drive(source)
    }

    /// One bounded drain per worker wake. A queued charged publication owns its
    /// slot until paint; a wake deferred behind it is serviced after that paint.
    pub(super) fn wrap_ready(&mut self) {
        if self.wrap.workspace.is_some() {
            self.wrap_sync_live();
        }
        if self.view.wrap_input_blocked() {
            return;
        }
        if self.wrap.cursor_damage.is_some() {
            self.wrap.deferred_wake = true;
            return;
        }
        if self.wrap_delivery_blocked() {
            return;
        }
        let live = self.wrap_live();
        let Some(host) = &mut self.wrap.shared else {
            return;
        };
        let result = if let Some(owner) = &mut self.wrap.workspace {
            match owner.drain_host(host, if live { self.view.editor_mut() } else { None }) {
                Ok(update) => Flow::Continue(update),
                Err(error) => {
                    return self.wrap_show_unwrapped(&error);
                }
            }
        } else {
            host.drain(if live { self.view.editor_mut() } else { None })
        };
        let update = match result {
            Flow::Continue(update) => update,
            Flow::Break(failure) => {
                self.wrap_show_unwrapped(&failure.error);
                let failure = match self.wrap.workspace.as_mut() {
                    Some(owner) => match owner.retain_drain_failure(failure) {
                        Flow::Continue(()) => None,
                        Flow::Break(failure) => Some(failure),
                    },
                    None => Some(failure),
                };
                self.wrap.exception.drain = failure;
                // A post-publication retirement failure may already have
                // committed cursor state. Clear the old body rather than leave
                // stale caret pixels; the complete charged update stays owned
                // by the retained failure until off-UI settlement.
                self.wrap_queue_damage(Damage { full: true, status: true, ..Default::default() });
                return;
            }
        };
        self.wrap.slow |= update.progress.is_some() || update.failure.is_some();
        if let Some(publication) = update.publication {
            (self.wrap.slow, self.wrap.held) = (false, None);
            if let Some(host) = &mut self.highlighting {
                host.scroll_prepared(&publication.damage);
            }
            let mut damage = Damage {
                full: false,
                scroll: if publication.damage.full { 0 } else { publication.damage.scroll },
                rows: publication.damage.changed_rows().collect(),
                status: true,
            };
            if let Some(cursor_damage) = publication.cursor_damage {
                let cursor = cursor_damage.damage();
                damage.status |= cursor.status;
                self.wrap.cursor_damage = Some(cursor_damage);
            }
            self.wrap_queue_damage(damage);
        }
        if let Some(error) = update.failure {
            if self.wrap.shared.as_mut().is_some_and(WrapHost::page_refused) {
                self.wrap_show_unwrapped(&error);
            } else {
                self.wrap_notice(format!("The cursor couldn't move there: {error}"));
            }
        } else if let Some(progress) = update.progress {
            if progress.scanned >= SLOW_WRAP_BYTES && self.view.notice() != WRAPPING {
                self.wrap_notice(WRAPPING.into());
            }
        } else if self.view.notice() == WRAPPING {
            self.wrap_notice(String::new());
        }
        self.wrap_again();
        if live
            && let (Some(host), Some(editor)) = (&mut self.wrap.shared, self.view.editor_mut())
            && host.answer_steps(editor)
        {
            self.wrap_queue_changed();
            self.wrap_sync_live();
        }
        self.wrap_lend_source();
        self.document_after_wrap_wake();
        self.box_follow();
        self.text_follow();
        self.wrap_run_waiting();
        // A frame that waited for this page is due, whatever became of it.
        if self.pending != Damage::default() && !self.wrap_holds_frame() {
            self.request_frame();
        }
    }

    /// The text on screen is from before an edit and its new page is a moment
    /// away. The frame waits for it, so a letter is one present, not a blank or
    /// half painted one first.
    pub(super) fn wrap_holds_frame(&self) -> bool {
        !self.wrap.slow && self.wrap.held.is_none_or(|since| since.elapsed() < SLOW_PAGE) && self.wrap_keeps_rows()
    }
    /// The same for a frame that is due now.
    pub(super) fn wrap_hold_frame(&mut self) -> bool {
        let holds = self.wrap_holds_frame();
        if holds {
            self.wrap.held.get_or_insert_with(std::time::Instant::now);
        }
        holds
    }
    /// The rows stay as they are in the body pixels until the next page.
    pub(super) fn wrap_keeps_rows(&self) -> bool {
        self.wrap_owns_text()
            && self.wrap_live()
            && self.wrap.shared.as_ref().is_some_and(WrapHost::keeps_rows)
            && self.wrap.painted.is_some()
            && self.wrap.painted == self.wrap.context.map(|context| window_key(context.key))
    }
    /// After the rows of a frame were painted; `None` if another body was.
    pub(super) fn wrap_rows_painted(&mut self, key: Option<LayoutKey>, painted: &[usize]) {
        self.wrap.painted = key.map(window_key);
        if key.is_some()
            && let (Some(page), Some(context)) = (self.wrap.shared.as_ref().and_then(WrapHost::page), self.wrap.context)
            && let Some(host) = &mut self.highlighting
        {
            host.painted_prepared(&self.view, page, context, painted);
        }
    }

    /// The page that the next click or letter needs is still being laid out.
    fn wrap_input_waits(&self) -> bool {
        let Some(host) = self.wrap.shared.as_ref().filter(|_| self.wrap_owns_text() && self.wrap_live()) else {
            return false;
        };
        host.mutation_gate() == MutationGate::RefusedPending || !self.wrap.waiting.is_empty()
    }
    /// False: not taken, the caller goes on.
    fn wrap_wait(&mut self, input: Waiting) -> bool {
        let tab = (self.view.active_id().0, self.view.input_epoch());
        if self.wrap.waiting_for != tab {
            self.wrap.waiting.clear();
            self.wrap.waiting_for = tab;
        }
        if self.wrap.waiting.len() == MAX_WAITING {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
        } else {
            self.wrap.waiting.push_back(input);
        }
        true
    }
    /// A letter or an editing command that has to wait for a cursor motion.
    pub(super) fn wrap_waits_with(&mut self, action: &input::Action) -> bool {
        let edits = match action {
            input::Action::Text(_) => true,
            input::Action::Command(id) => {
                *id != "edit.copy"
                    && ["edit.", "motion.", "selection.", "search.replace"].iter().any(|prefix| id.starts_with(prefix))
            }
        };
        self.wrap_sync_live();
        edits && self.wrap_input_waits() && self.wrap_wait(Waiting::Edit(action.clone()))
    }
    /// A press in the text before its page is there. The row under the pointer
    /// is only known then.
    pub(super) fn wrap_waits_with_press(&mut self) -> bool {
        self.wrap_sync_live();
        let waits = self.wrap_owns_text()
            && self.wrap_live()
            && (self.wrap_page().is_none() && !self.wrap.slow || !self.wrap.waiting.is_empty());
        waits && self.wrap_wait(Waiting::Press(self.pointer, self.mods))
    }
    pub(super) fn wrap_waits_with_release(&mut self) -> bool {
        let pressed = self.wrap.waiting.iter().any(|input| matches!(input, Waiting::Press(..)));
        pressed && self.wrap_wait(Waiting::Release(self.pointer))
    }
    fn wrap_run_waiting(&mut self) {
        if self.wrap.waiting_for != (self.view.active_id().0, self.view.input_epoch()) {
            self.wrap.waiting.clear();
        }
        while !self.wrap.waiting.is_empty() && self.wrap_page().is_some() && self.wrap_mutation_ready() {
            // The queue is out of the way, or the input would wait again.
            let mut rest = std::mem::take(&mut self.wrap.waiting);
            let (pointer, mods) = (self.pointer, self.mods);
            match rest.pop_front().expect("waiting input") {
                Waiting::Edit(action) => self.edit(action),
                Waiting::Press(at, with) => {
                    (self.pointer, self.mods) = (at, with);
                    self.text_press();
                }
                Waiting::Release(at) => {
                    if at != self.text_drag_start() {
                        self.pointer = at;
                        self.text_drag_to();
                    }
                    self.text_release();
                }
            }
            (self.pointer, self.mods) = (pointer, mods);
            rest.append(&mut self.wrap.waiting);
            self.wrap.waiting = rest;
        }
    }
    fn wrap_mutation_ready(&self) -> bool {
        self.wrap.shared.as_ref().is_some_and(|host| host.mutation_gate() == MutationGate::Allowed)
    }

    /// Return true to service ONE deferred wake after the current paint. This
    /// does not itself request another frame and is never called from idle.
    pub(super) fn wrap_frame_painted(&mut self) -> bool {
        self.wrap.cursor_damage = None;
        std::mem::take(&mut self.wrap.deferred_wake)
    }

    fn wrap_queue_damage(&mut self, mut damage: Damage) {
        damage.rows.extend(self.sync_aids(damage.scroll));
        if damage == Damage::default() {
            return;
        }
        let rows = self.wrap.context.map_or(0, |context| usize::from(context.key.geometry.rows));
        if self.document.live.update.is_some() {
            self.document.live.row_shift = self.document.live.row_shift.saturating_sub(damage.scroll);
        }
        queue_damage(&mut self.pending, damage, rows, self.font.as_mut());
        // Many worker wakes before one present must not accumulate duplicate
        // viewport rows into a growing retained Vec.
        self.pending.rows.retain(|row| *row < rows);
        self.pending.rows.sort_unstable();
        self.pending.rows.dedup();
        self.request_frame();
    }

    pub(super) fn wrap_geometry_pending(&mut self) {
        if let Some(host) = &mut self.wrap.shared {
            let cancelled = host.cancel(CancelReason::GeometryChanged);
            if cancelled.records != 0 {
                self.wrap_notice("The window changed; press the key again".into());
            }
        }
        self.wrap.context = None;
        self.wheel.clear();
    }

    fn wrap_notice(&mut self, notice: String) {
        let damage = self.view.set_notice(notice);
        self.wrap_queue_damage(damage);
    }

    pub(super) fn wrap_mutation_allowed(&mut self) -> bool {
        if self.document_input_blocked() {
            self.wrap_notice("This file can't be edited right now. Save a copy, then reopen it".into());
            return false;
        }
        if self.wrap_delivery_blocked() {
            self.wrap_notice("This file can't be edited right now. Turn word wrap off to continue".into());
            return false;
        }
        if self.view.wrap_input_blocked() {
            self.wrap_notice("Word wrap is being turned off…".into());
            return false;
        }
        if self.wrap_owns_text() && !self.wrap_live() {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
            return false;
        }
        let Some(host) = self.wrap.shared.as_ref().filter(|_| self.wrap_live() && !self.wrap_unwrapped()) else {
            return true;
        };
        match host.mutation_gate() {
            MutationGate::Allowed => true,
            MutationGate::RefusedPending => {
                self.wrap_notice("Still moving the cursor. Press Escape to stop".into());
                false
            }
            MutationGate::RefusedFailed => {
                self.wrap_notice("The cursor couldn't move there. Press Escape, then try again".into());
                false
            }
        }
    }

    /// Command IDs arrive AFTER palette/keymap/Vim resolution, preserving binds.
    pub(super) fn wrap_navigate(&mut self, command: &str, count: u32, extend: bool) -> bool {
        let motion = match command {
            "motion.up" => VisualMotion::Up,
            "motion.down" => VisualMotion::Down,
            "motion.pageUp" => VisualMotion::PageUp,
            "motion.pageDown" => VisualMotion::PageDown,
            _ => return false,
        };
        if !self.wrap_owns_text() {
            return false;
        }
        if !self.wrap_live() {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
            return true;
        }
        let host = self.wrap.shared.as_mut().expect("live host");
        let editor = self.view.editor_mut().expect("live editor");
        if let Err(error) = host.navigate(motion, count, extend) {
            self.wrap_refused("The cursor couldn't move there", &error);
        } else if host.answer_steps(editor) {
            self.wrap_queue_changed();
            self.apply(Damage { status: true, ..Default::default() });
        }
        self.wrap_lend_source();
        true
    }

    /// Accept already normalized, signed visual rows from the existing wheel.
    /// Horizontal/Shift-wheel is consumed while wrap owns the text body.
    pub(super) fn wrap_wheel(&mut self, vertical: i64, horizontal: i64) -> bool {
        if self.markdown_pointer() {
            return false;
        }
        // Shift turns the wheel sideways, where there is nothing to scroll.
        self.wrap_scroll_rows(if horizontal == 0 && !self.mods.shift_key() { vertical } else { 0 })
    }
    // Markdown Split shares the editor's scroll owner even when the pointer
    // is over its preview. Keep prepared navigation on the existing worker.
    pub(super) fn wrap_scroll_rows(&mut self, vertical: i64) -> bool {
        if !self.wrap_owns_text() {
            return false;
        }
        if !self.wrap_live() {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
            return true;
        }
        if vertical != 0
            && let Err(error) = self.wrap.shared.as_mut().expect("live host").scroll(vertical)
        {
            self.wrap_refused("Couldn't scroll there", &error);
        }
        self.wrap_lend_source();
        true
    }
    fn wrap_refused(&mut self, what: &str, error: &WrapHostInputError) {
        self.wrap_notice(match error {
            WrapHostInputError::Wrap(error) => format!("{what}: {error}"),
            WrapHostInputError::Queue(_) => "Still wrapping the text; try again in a moment".into(),
        });
    }

    /// One step of a drag at the edge. False if the view can't scroll now.
    pub(super) fn wrap_drag_scroll(&mut self, rows: i64) -> bool {
        let accepted = self.wrap_live()
            && !self.wrap_waiting()
            && self.wrap.shared.as_mut().is_some_and(|host| host.scroll(rows).is_ok());
        self.wrap_lend_source();
        accepted
    }
    /// Take back a step whose page has not arrived.
    pub(super) fn wrap_drag_cancel(&mut self) {
        if let Some(host) = &mut self.wrap.shared {
            host.cancel_steps(CancelReason::Escape);
        }
        self.wrap_lend_source();
    }

    pub(super) fn wrap_fill(&mut self, anchor: TopAnchor) -> WrapResult<()> {
        if !self.wrap_live() {
            return Err(WrapError::Stale);
        }
        self.wrap.shared.as_mut().expect("live host").request_fill(anchor)?;
        self.wrap_lend_source();
        Ok(())
    }

    /// The main cursor stays on screen, with as little scrolling as possible.
    pub(super) fn wrap_reveal_cursor(&mut self) {
        if self.wrap_live() && self.wrap.shared.as_mut().expect("live host").reveal_cursor().is_ok() {
            self.wrap_lend_source();
        }
    }

    #[cfg(test)]
    pub(super) fn wrap_hit_test(&self, row: usize, cell: usize) -> Option<SourcePoint> {
        self.wrap_page()?.hit_test(row, cell)
    }

    pub(super) fn wrap_pointer(&mut self, extend: bool) -> bool {
        if !self.wrap_owns_text() || self.markdown_pointer() {
            return false;
        }
        if !self.wrap_live() {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
            return true;
        }
        let body = self.body_area();
        let (cw, ch) = self.font.as_ref().map_or((8, 16), |font| (font.cw.max(1), font.ch.max(1)));
        let text_x = self.text_start_px(cw);
        let text = Rect {
            x: body.x + text_x,
            y: body.y,
            w: body.width.saturating_sub(text_x + self.ui.bar),
            h: self.text_rows() * ch,
        };
        if !text.contains(self.pointer) && !self.selecting {
            return false;
        }
        let Some(page) = self.wrap_page() else {
            self.wrap_notice("Still wrapping the text; try again in a moment".into());
            return true;
        };
        let row = (self.pointer.1.saturating_sub(text.y) / ch).min(page.rows().len().saturating_sub(1));
        let cell = (self.pointer.0.saturating_sub(text.x) / cw).min(usize::from(page.key.geometry.columns));
        let host = self.wrap.shared.as_mut().expect("live host");
        let editor = self.view.editor_mut().expect("live editor");
        let cursors = editor.external_cursor_generation().ok();
        if let Err(error) = host.hit(editor, row, cell, extend) {
            self.wrap_notice(format!("Couldn't select that: {error}"));
        } else if cursors != editor.external_cursor_generation().ok() {
            self.wrap_queue_changed();
            self.apply(Damage { status: true, ..Default::default() });
        }
        true
    }

    /// The page on screen is about to be replaced.
    pub(super) fn wrap_waiting(&self) -> bool {
        self.wrap_owns_text()
            && (self.wrap.shared.as_ref().is_some_and(WrapHost::page_moving) || self.wrap_page().is_none())
    }
    /// The line of the main cursor. The page knows it for its own rows.
    pub(super) fn wrap_active_line(&self) -> Option<u64> {
        let editor = self.view.editor()?;
        let host = self.wrap.shared.as_ref();
        self.wrap_page()
            .and_then(|page| {
                let cursor = host?.visual_cursors()?.get(host?.primary_index()?)?;
                let point = SourcePoint { byte: cursor.head, affinity: cursor.head_affinity };
                Some(page.rows().get(page.row_of(point)?)?.logical_line)
            })
            .or_else(|| editor.byte_position(editor.primary_cursor().head).ok().map(|position| position.0))
    }

    pub(super) fn wrap_cancel(&mut self) -> bool {
        let unwrapped = self.wrap_unwrapped();
        let Some(host) = self.wrap.shared.as_mut().filter(|_| !unwrapped) else {
            return false;
        };
        let pending = host.mutation_gate() != MutationGate::Allowed || !self.wrap.waiting.is_empty();
        host.cancel_steps(CancelReason::Escape);
        self.wrap.waiting.clear();
        if pending {
            self.wrap_notice("Stopped".into());
        }
        self.wrap_lend_source();
        pending
    }

    pub(super) fn wrap_retry(&mut self) -> WrapResult<()> {
        if !self.wrap_live() {
            return Err(WrapError::Stale);
        }
        self.wrap.shared.as_mut().expect("live host").retry_relative()
    }

    pub(super) fn wrap_caret(&self, byte: u64, affinity: CaretAffinity) -> Option<VisualPoint> {
        self.wrap_page()?.source_to_screen(byte, affinity)
    }

    #[cfg(test)]
    pub(super) fn wrap_selection_cells(&self, row: usize, source: Range<u64>) -> impl Iterator<Item = Range<u16>> + '_ {
        self.wrap_page().into_iter().flat_map(move |page| page.selection_cells(row, source.clone()))
    }

    #[cfg(test)]
    pub(super) fn wrap_syntax_windows(&self) -> &[Range<u64>] {
        self.wrap_page().map_or(&[], LayoutPage::syntax_windows)
    }

    pub(super) fn wrap_paint_identity(&self) -> Option<(LayoutKey, u64)> {
        Some((self.wrap_page()?.key, self.wrap.context?.path_generation))
    }

    #[cfg(test)]
    pub(super) fn wrap_check_syntax_request(&self, source: Range<u64>, margin: usize) -> WrapResult<()> {
        self.wrap_page().ok_or(WrapError::Stale)?.check_syntax_request(source, margin)
    }

    /// Source intervals are never stretched across giant opaque coverage.
    /// Include empty ranges for carets at EOL; affinity is resolved for paint.
    pub(super) fn wrap_damage_source(&self, source: Range<u64>) -> Damage {
        let Some(page) = self.wrap_page() else {
            return Damage::default();
        };
        Damage {
            rows: page
                .rows()
                .iter()
                .enumerate()
                .filter_map(|(row, visual)| {
                    (source.start <= visual.source_coverage.end && visual.source_coverage.start <= source.end)
                        .then_some(row)
                })
                .collect(),
            ..Default::default()
        }
    }

    pub(super) fn wrap_source_scrollbar(&self) -> Option<scrollbar::Bar> {
        let page = self.wrap_page()?;
        let total = self.view.editor()?.document().hex_source(self.view.active_id().0).len;
        let extent = page.scroll_extent(total);
        let end = page.rows().last().map_or(extent.source_position, |row| row.source_coverage.end);
        let visible = end.saturating_sub(extent.source_position).max(1);
        Some(scrollbar::Bar::sized(
            0,
            self.body_area().height.saturating_sub(self.ui.bar),
            visible,
            total.max(visible),
            extent.source_position,
            self.ui.min_thumb,
        ))
    }

    pub(super) fn wrap_font_changed(&mut self) {
        self.wrap.font = None;
        self.wrap.font_key = None;
        if self.wrap_owns_text() {
            self.wrap_queue_damage(Damage {
                rows: (0..self.text_rows()).collect(),
                status: true,
                ..Default::default()
            });
        }
    }

    pub(super) fn wrap_prepare_font(&mut self) {
        let (Some(ui), Some(editor)) = (self.ui_font.as_ref(), self.font.as_ref()) else {
            return;
        };
        let key = (ui.id(), editor.generation, editor.px.to_bits());
        if self.wrap.font_key != Some(key) {
            self.wrap.font = ui.variant(editor.px);
            self.wrap.font_key = Some(key);
        }
    }

    /// Paint into the existing retained body; ROOT copies/composites/presents
    /// exactly its queued damage. Spans already passed the wrapped syntax fence.
    #[cfg(test)]
    pub(super) fn wrap_paint_row(&mut self, row: usize, spans: &[&kwil_view_model::highlighting::Span]) -> bool {
        if !self.wrap_owns_text() {
            return false;
        }
        self.wrap_prepare_font();
        let body = self.body_area();
        let (cw, ch) = self.font.as_ref().map_or((8, 16), |font| (font.cw.max(1), font.ch.max(1)));
        let gutter_cols = self.gutter_cols();
        let pad_left = text_pad_left(&self.ui);
        let caret_w = caret_width(&self.ui);
        let caret_ins = caret_inset(&self.ui, ch);
        let active_line = self.view.editor().and_then(|e| e.byte_position(e.primary_cursor().head).ok().map(|p| p.0));
        let show_ws = self.settings.editor.show_whitespace;
        let Some(context) = self.wrap.context else {
            paint_row(
                &mut self.body_pixels,
                body.width,
                row,
                cw,
                ch,
                None,
                None,
                self.font.as_mut(),
                &theme_ui::chrome(),
                &[],
                &[],
                std::iter::empty(),
                gutter_cols,
                pad_left,
                caret_w,
                caret_ins,
                active_line,
                show_ws,
                aids_ui::Aid { row: None, tab: 4, metrics: &self.ui },
            );
            return true;
        };
        let live = self.wrap_live();
        let page =
            self.wrap.shared.as_ref().filter(|_| live).and_then(WrapHost::page).filter(|page| page.key == context.key);
        let cursors = self.wrap.shared.as_ref().filter(|_| live).and_then(WrapHost::visual_cursors).unwrap_or(&[]);
        let theme = &theme_ui::chrome();
        let hits = self.search_panel.visible_hits(self.view.active_id(), context.key.source.revision);
        let font = self.wrap.font.as_mut().map(font::UiFont::monospace);
        paint_row(
            &mut self.body_pixels,
            body.width,
            row,
            cw,
            ch,
            page,
            font,
            self.font.as_mut(),
            theme,
            cursors,
            spans,
            hits.iter().map(|hit| hit.offset..hit.offset.saturating_add(hit.len)),
            gutter_cols,
            pad_left,
            caret_w,
            caret_ins,
            active_line,
            show_ws,
            aids_ui::Aid {
                row: self.aids.row(row),
                tab: usize::from(self.settings.editor.tab_size),
                metrics: &self.ui,
            },
        );
        true
    }

    #[cfg(test)]
    pub(super) fn wrap_stop(&mut self) -> Option<Stop> {
        // Registered production owners must use pre-exit DocumentWorker
        // settlement. This fallback is only an unregistered, never-lent host.
        if self.wrap.workspace.is_some() {
            return None;
        }
        self.wrap.context = None;
        self.wrap.deferred_wake = false;
        self.wrap.shared.take().map(|host| Stop {
            ticket: host.stop(),
            failure: self.wrap.exception.drain.take(),
            cursor_damage: self.wrap.cursor_damage.take(),
        })
    }
}

/// Atom colour uses absolute source overlap. Opaque/invalid atoms never index
/// syntax using their marker text, whose bytes have no source equivalence.
/// Shown while a very long line is still being wrapped.
const WRAPPING: &str = "Wrapping long lines…";
/// Wrapping less than this finishes too fast to be worth a message.
const SLOW_WRAP_BYTES: u64 = 4 << 20;

fn atom_color(atom: &PaintAtom, spans: &[&kwil_view_model::highlighting::Span], fallback: u32) -> u32 {
    if atom.kind != AtomKind::Normal {
        return fallback;
    }
    let first = spans.partition_point(|span| span.range.end as u64 <= atom.source.start);
    spans
        .get(first)
        .filter(|span| (span.range.start as u64) <= atom.source.start && atom.source.start < span.range.end as u64)
        .map_or(fallback, |span| theme_ui::syntax_rgb(span.class))
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    pixels: &mut [u32],
    stride: usize,
    row: usize,
    cw: usize,
    ch: usize,
    page: Option<&LayoutPage>,
    _ui_font: Option<&mut font::UiFont>,
    editor_font: Option<&mut Font>,
    theme: &UiTheme,
    cursors: &[VisualCursor],
    spans: &[&kwil_view_model::highlighting::Span],
    hits: impl Iterator<Item = Range<u64>>,
    gutter_cols: usize,
    pad_left: usize,
    caret_w: usize,
    caret_ins: usize,
    active_line: Option<u64>,
    show_whitespace: bool,
    aid: aids_ui::Aid<'_>,
) {
    if stride == 0 || cw == 0 || ch == 0 {
        return;
    }
    let y = row.saturating_mul(ch);
    let height = ch.min((pixels.len() / stride).saturating_sub(y));
    if height == 0 {
        return;
    }
    let background = theme_ui::rgb(theme, UiRole::Background);
    let gutter_px = (gutter_cols * cw).min(stride);
    let gutter = Rect { x: 0, y, w: gutter_px, h: height };
    let Some((page, visual)) = page.and_then(|page| Some((page, page.rows().get(row)?))) else {
        // The gutter runs on past the end of the text, without line numbers.
        Canvas::new(pixels, stride).fill(Rect { x: 0, y, w: stride, h: height }, background);
        aids_ui::gutter(&mut Canvas::new(pixels, stride), theme, gutter, aids_ui::Aid { row: None, ..aid });
        return;
    };
    let text_x = (gutter_px + pad_left).min(stride);
    let gbg = theme_ui::rgb(theme, UiRole::GutterBackground);
    let foreground = theme_ui::rgb(theme, UiRole::Foreground);
    let is_active_line = active_line == Some(visual.logical_line);
    let base_bg = if is_active_line { theme_ui::rgb(theme, UiRole::LineHighlight) } else { background };
    aids_ui::gutter(&mut Canvas::new(pixels, stride), theme, gutter, aid);
    Canvas::new(pixels, stride).fill(Rect { x: gutter_px, y, w: stride - gutter_px, h: height }, base_bg);
    let columns = usize::from(page.key.geometry.columns);
    let right = text_x.saturating_add(columns * cw).min(stride);

    // Collect highlight backgrounds BEFORE drawing glyphs so glyphs keep full contrast.
    let mut bg_spans: Vec<BgSpan> = Vec::new();
    let mut words = aids_ui::HitSpans::new(theme, aid);
    let row_start = visual.source_coverage.start;
    for atom in page.atoms(row).iter().take_while(|_| !aid.row.is_none_or(|row| row.occurrences.is_empty())) {
        let source = atom.source.start.saturating_sub(row_start)..atom.source.end.saturating_sub(row_start);
        words.cell(source, usize::from(atom.cells.start).min(columns)..usize::from(atom.cells.end).min(columns));
    }
    bg_spans.append(&mut words.spans);
    let search_color = crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::SearchMatch), SEARCH_BLEND);
    // A selection that is exactly a match is the current one (see `frame_match`).
    let mut selected_match = false;
    for hit in hits {
        selected_match |=
            !hit.is_empty() && cursors.iter().any(|c| hit == (c.anchor.min(c.head)..c.anchor.max(c.head)));
        for cells in page.selection_cells(row, hit) {
            let start = usize::from(cells.start).min(columns);
            let end = usize::from(cells.end).min(columns);
            if end > start {
                bg_spans.push(BgSpan { start, end, color: search_color });
            }
        }
    }
    let selections = bg_spans.len();
    let selection_color = if selected_match {
        crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::SearchMatch), CURRENT_BLEND)
    } else {
        crate::canvas::blend(base_bg, theme_ui::rgb(theme, UiRole::Selection), SELECTION_BLEND)
    };
    for cursor in cursors {
        for cells in page.selection_cells(row, cursor.anchor.min(cursor.head)..cursor.anchor.max(cursor.head)) {
            let start = usize::from(cells.start).min(columns);
            let end = usize::from(cells.end).min(columns);
            if end > start {
                bg_spans.push(BgSpan { start, end, color: selection_color });
            }
        }
    }
    for span in &bg_spans {
        let x0 = (text_x + span.start * cw).min(right);
        let x1 = (text_x + span.end * cw).min(right);
        if x1 > x0 {
            Canvas::new(pixels, stride).fill(Rect { x: x0, y, w: x1 - x0, h: height }, span.color);
        }
    }

    let ws_color = theme_ui::rgb(theme, UiRole::Whitespace);
    if let Some(font) = editor_font {
        // Use the monospace editor Font for line numbers so toggling wrap never jumps faces.
        if !visual.continuation {
            let num_width = gutter_cols.saturating_sub(2);
            let num = format!("{:>width$} ", visual.logical_line + 1, width = num_width);
            let num_fg = if is_active_line { foreground } else { theme_ui::rgb(theme, UiRole::GutterForeground) };
            draw_text(pixels, stride, font, 0, y, num.as_bytes(), gutter_cols.saturating_sub(1), num_fg, gbg);
        }
        for atom in page.atoms(row) {
            let col0 = usize::from(atom.cells.start).min(columns);
            let col1 = usize::from(atom.cells.end).min(columns);
            let x = text_x + col0 * cw;
            let end = (text_x + col1 * cw).min(right);
            if x >= end {
                continue;
            }
            if atom.is_tab() {
                if show_whitespace {
                    draw_whitespace_tab(pixels, stride, x, y, end - x, height, ws_color);
                }
                continue;
            }
            let color = atom_color(&atom, spans, foreground);
            let width = col1.saturating_sub(col0);
            if atom.text().bytes().all(|byte| (32..127).contains(&byte)) {
                for (index, byte) in atom.text().bytes().take(width).enumerate() {
                    let left = x + index * cw;
                    if left >= end {
                        break;
                    }
                    if byte == b' ' {
                        if show_whitespace {
                            draw_whitespace_space(pixels, stride, left, y, (end - left).min(cw), height, ws_color);
                        }
                    } else {
                        let cell_bg = bg_at(col0 + index, base_bg, &bg_spans);
                        copy_atom_tile(
                            pixels,
                            stride,
                            left,
                            y,
                            cw,
                            ch,
                            (end - left).min(cw),
                            height,
                            font.tile(byte, color, cell_bg),
                        );
                    }
                }
            } else {
                let cell_bg = bg_at(col0, base_bg, &bg_spans);
                // Existing configured editor face/cache/worker; the display
                // payload is bounded and never laid out into source positions.
                let key = shaping::TileKey { text: atom.text().into(), columns: width, fg: color, bg: cell_bg };
                if let Some(tile) = font.unicode_tile(key, y) {
                    copy_atom_tile(pixels, stride, x, y, width * cw, ch, end - x, height, tile);
                } else {
                    copy_atom_tile(
                        pixels,
                        stride,
                        x,
                        y,
                        cw,
                        ch,
                        (end - x).min(cw),
                        height,
                        font.tile(b'?', color, cell_bg),
                    );
                }
            }
        }
    }
    let area = Rect { x: text_x, y, w: right - text_x, h: height };
    aids_ui::guides(&mut Canvas::new(pixels, stride), theme, area, cw, aid);
    for span in bg_spans[selections..].iter().filter(|_| selected_match) {
        frame_match(
            pixels,
            stride,
            Rect { x: text_x + span.start * cw, y, w: (span.end - span.start) * cw, h: height },
            theme,
        );
    }
    let cursor_color = theme_ui::rgb(theme, UiRole::Cursor);
    let caret_h = height.saturating_sub(2 * caret_ins).max(1);
    for cursor in cursors {
        if let Some(point) = page.source_to_screen(cursor.head, cursor.head_affinity)
            && point.row == row
            && columns != 0
        {
            let x = (text_x + usize::from(point.cell) * cw).min(right.saturating_sub(caret_w));
            Canvas::new(pixels, stride)
                .fill(Rect { x, y: y + caret_ins, w: caret_w.min(right.saturating_sub(x)), h: caret_h }, cursor_color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_atom_tile(
    pixels: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    tile_width: usize,
    tile_height: usize,
    width: usize,
    height: usize,
    tile: &[u32],
) {
    let width = width.min(tile_width).min(stride.saturating_sub(x));
    let height = height.min(tile_height).min((pixels.len() / stride.max(1)).saturating_sub(y));
    if tile_width == 0 || width == 0 {
        return;
    }
    for line in 0..height.min(tile.len() / tile_width) {
        let target = (y + line) * stride + x;
        pixels[target..target + width].copy_from_slice(&tile[line * tile_width..line * tile_width + width]);
    }
}

#[cfg(test)]
#[path = "wrap_input_tests.rs"]
mod input_tests;
#[cfg(test)]
mod tests {
    use super::*;
    fn settle_host(
        mut ticket: WrapHostSettlementTicket,
    ) -> Result<(), kwil_view_model::wrap_host::WrapHostSettlementFailure> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match ticket.settle(deadline.saturating_duration_since(Instant::now())) {
                Err(failure) if matches!(failure.error, WrapError::ThreadExitPending) && Instant::now() < deadline => {
                    ticket = failure.ticket;
                    std::thread::park_timeout(
                        Duration::from_millis(1).min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                result => return result,
            }
        }
    }
    fn settle_workspace(
        mut ticket: WorkspaceWrapSettlementTicket,
    ) -> Result<
        kwil_view_model::workspace_wrap::WorkspaceWrapSettled,
        kwil_view_model::workspace_wrap::WorkspaceWrapSettlementFailure,
    > {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match ticket.settle(deadline.saturating_duration_since(Instant::now())) {
                Err(failure) if matches!(failure.error, WrapError::ThreadExitPending) && Instant::now() < deadline => {
                    ticket = *failure.ticket;
                    std::thread::park_timeout(
                        Duration::from_millis(1).min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                result => return result,
            }
        }
    }
    use kwil_view_model::visual_rows::{SOURCE_WINDOW, SnapshotSource, SourceIdentity};
    use std::{
        io,
        sync::{
            Condvar, Mutex,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        thread::ThreadId,
        time::{Duration, Instant},
    };

    pub(super) fn geometry(app: &mut App, columns: usize, rows: usize) {
        let text_x = app.text_start_px(8);
        app.size =
            (text_x + columns * 8 + app.ui.bar, app.ui.menu + app.ui.tabs + app.ui.status + app.ui.bar + rows * 16);
        app.view.set_rows(rows);
        let body = app.body_area();
        app.body_pixels.resize(body.width * body.height, 0xabcdef);
    }

    fn context(app: &App) -> WrapHostContext {
        let source = app.view.editor().unwrap().document().hex_source(app.view.active_id().0);
        WrapHostContext {
            enabled: true,
            key: LayoutKey {
                source: SourceIdentity {
                    document_id: source.document,
                    source_epoch: source.epoch,
                    incarnation: 1,
                    revision: source.revision,
                },
                input_epoch: app.view.input_epoch(),
                body: BodyOwner::Text,
                geometry: LayoutGeometry { tab_size: 4, ..Default::default() },
                ..Default::default()
            },
            path_generation: 0,
            cursor_generation: 0,
        }
    }

    fn host(text: &str, columns: usize, rows: usize) -> (App, mpsc::Receiver<UserEvent>) {
        let (mut app, receiver) = crate::search_ui::host_dispatch_tests::host(text);
        app.wrap.manual_injection = true;
        app.settings.editor.word_wrap = true;
        geometry(&mut app, columns, rows);
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.wrap_sync(context(&app)).unwrap();
        // The first repaint would otherwise find a new tab and end a drag.
        app.sync_hex_host();
        (app, receiver)
    }

    /// These tests operate the actual App, fixed host worker and event proxy.
    /// Every source operation that can touch bytes asserts it is OFF the UI.
    struct Source {
        snapshot: SnapshotSource,
        ui: ThreadId,
        reads: AtomicUsize,
        gate: Option<Arc<Gate>>,
    }
    struct Gate {
        entered: mpsc::SyncSender<()>,
        release: Mutex<bool>,
        changed: Condvar,
    }
    impl Gate {
        fn open(&self) {
            *self.release.lock().unwrap() = true;
            self.changed.notify_all();
        }
    }
    impl Drop for Gate {
        fn drop(&mut self) {
            *self.release.get_mut().unwrap() = true;
            self.changed.notify_all();
        }
    }
    impl Source {
        fn capture(app: &App, gate: Option<Arc<Gate>>) -> Arc<Self> {
            let identity = app.wrap.context.unwrap().key.source;
            Arc::new(Self {
                snapshot: SnapshotSource::new(identity, app.view.editor().unwrap().document().snapshot()),
                ui: std::thread::current().id(),
                reads: AtomicUsize::new(0),
                gate,
            })
        }
    }
    impl WrapSource for Source {
        fn identity(&self) -> SourceIdentity {
            self.snapshot.identity()
        }
        fn len(&self) -> u64 {
            self.snapshot.len()
        }
        fn line_count(&self) -> u64 {
            self.snapshot.line_count()
        }
        fn run_layout(
            self: Arc<Self>,
            engine: kwil_view_model::visual_rows::LayoutEngine,
            request: kwil_view_model::visual_rows::TaskRequest,
            driver: &mut dyn kwil_view_model::visual_rows::TaskDriver,
        ) -> kwil_view_model::visual_rows::WorkerExit {
            let identity = self.identity();
            match FixtureSnapshot::try_with_owner(self, identity, engine.budget()) {
                Ok(source) => {
                    kwil_view_model::visual_rows::run_cooperative(FixtureTaskSource(source), engine, request, driver)
                }
                Err(refused) => kwil_view_model::visual_rows::WorkerExit {
                    engine,
                    source: refused.owner,
                    request: Some(request),
                    output: None,
                    end: kwil_view_model::visual_rows::WorkerEnd::Refused(refused.error),
                },
            }
        }
    }
    impl Source {
        fn before_read(&self, length: usize) -> io::Result<()> {
            assert_ne!(std::thread::current().id(), self.ui, "source read performed on GUI thread");
            assert!(length <= SOURCE_WINDOW);
            if self.reads.fetch_add(1, Ordering::AcqRel) == 0
                && let Some(gate) = &self.gate
            {
                let _ = gate.entered.try_send(());
                let (released, timeout) = gate
                    .changed
                    .wait_timeout_while(gate.release.lock().unwrap(), Duration::from_secs(3), |released| !*released)
                    .unwrap();
                if timeout.timed_out() && !*released {
                    return Err(io::Error::other("test read hold timed out"));
                }
            }
            Ok(())
        }
    }
    use kwil_view_model::{
        snapshot_layout_source::{SnapshotLayoutSource as FixtureSnapshot, SnapshotOwner as FixtureSnapshotOwner},
        visual_rows::{
            CooperativeSource as FixtureCooperative, LineSpan as FixtureLineSpan, Provenance as FixtureProvenance,
            Rank as FixtureRank, ReadWork as FixtureWork, SourceMetadata as FixtureMetadata, TaskPoll as FixturePoll,
        },
    };
    use std::sync::atomic::AtomicBool;
    impl FixtureSnapshotOwner for Source {
        fn snapshot(&self) -> &kwil_core_text::Snapshot {
            FixtureSnapshotOwner::snapshot(&self.snapshot)
        }
    }
    struct FixtureTaskSource(FixtureSnapshot<Arc<Source>>);
    impl kwil_view_model::visual_rows::SessionSource for FixtureTaskSource {
        fn into_transport(self) -> Arc<dyn WrapSource> {
            self.0.into_owner()
        }
    }
    impl FixtureCooperative for FixtureTaskSource {
        type LineQuery = <FixtureSnapshot<Arc<Source>> as FixtureCooperative>::LineQuery;
        type RankQuery = <FixtureSnapshot<Arc<Source>> as FixtureCooperative>::RankQuery;
        type ReadQuery = <FixtureSnapshot<Arc<Source>> as FixtureCooperative>::ReadQuery;
        type ProvenanceQuery = <FixtureSnapshot<Arc<Source>> as FixtureCooperative>::ProvenanceQuery;
        fn metadata(&self) -> FixtureMetadata {
            self.0.metadata()
        }
        fn new_line_query(&self, at: u64) -> Self::LineQuery {
            self.0.new_line_query(at)
        }
        fn new_rank_query(&self, at: u64) -> Self::RankQuery {
            self.0.new_rank_query(at)
        }
        fn new_provenance_query(&self, at: u64) -> Self::ProvenanceQuery {
            self.0.new_provenance_query(at)
        }
        fn new_read_query(
            &self,
            at: u64,
            length: usize,
            budget: &AllocationBudget,
        ) -> Result<Self::ReadQuery, WrapError> {
            self.0.new_read_query(at, length, budget)
        }
        fn poll_line(
            &self,
            query: &mut Self::LineQuery,
            work: &mut FixtureWork,
            cancel: &AtomicBool,
        ) -> FixturePoll<FixtureLineSpan> {
            assert_ne!(std::thread::current().id(), self.0.owner().ui, "line lookup performed on GUI thread");
            self.0.poll_line(query, work, cancel)
        }
        fn poll_rank(
            &self,
            query: &mut Self::RankQuery,
            work: &mut FixtureWork,
            cancel: &AtomicBool,
        ) -> FixturePoll<FixtureRank> {
            assert_ne!(std::thread::current().id(), self.0.owner().ui, "offset lookup performed on GUI thread");
            self.0.poll_rank(query, work, cancel)
        }
        fn poll_read(
            &self,
            query: &mut Self::ReadQuery,
            output: &mut [u8],
            work: &mut FixtureWork,
            cancel: &AtomicBool,
        ) -> FixturePoll<usize> {
            if let Err(error) = self.0.owner().before_read(output.len()) {
                return FixturePoll::Failed(kwil_view_model::visual_rows::InputError::Io(error).into());
            }
            self.0.poll_read(query, output, work, cancel)
        }
        fn poll_provenance(
            &self,
            query: &mut Self::ProvenanceQuery,
            work: &mut FixtureWork,
            cancel: &AtomicBool,
        ) -> FixturePoll<FixtureProvenance> {
            assert_ne!(std::thread::current().id(), self.0.owner().ui, "provenance lookup performed on GUI thread");
            self.0.poll_provenance(query, work, cancel)
        }
    }

    fn submit(app: &mut App, source: Arc<dyn WrapSource>) {
        if let Flow::Break(refusal) = app.wrap_drive(source) {
            panic!("unexpected admission refusal: {:?}", refusal.error);
        }
    }

    /// Mirrors the common body copy seam while invoking production row paint;
    /// no native window or font lookup is needed for mapping/overlay assertions.
    fn paint(app: &mut App) {
        let damage = std::mem::take(&mut app.pending);
        let context = app.wrap.context.unwrap();
        let rows = usize::from(context.key.geometry.rows);
        let stride = app.body_area().width;
        let ch = app.ch();
        if damage.scroll != 0 && !damage.full {
            let shift = damage.scroll.unsigned_abs() as usize * ch;
            let keep = rows * ch - shift;
            let (from, to) = if damage.scroll > 0 { (shift, 0) } else { (0, shift) };
            app.body_pixels.copy_within(from * stride..(from + keep) * stride, to * stride);
        }
        let dirty = if damage.full { (0..rows).collect() } else { damage.rows };
        for row in dirty {
            assert!(app.wrap_paint_row(row, &[]));
        }
        if app.wrap_frame_painted() {
            app.wrap_ready();
        }
    }

    fn worker_event(app: &mut App, event: UserEvent) {
        match event {
            UserEvent::WrapReady => app.wrap_ready(),
            // Split/preview shares the App proxy with the Markdown worker.
            // Its completion cannot satisfy wrap retirement or layout readiness.
            UserEvent::MarkdownReady(completion) => app.markdown_ready(*completion),
            _ => panic!("unexpected wake in wrap App test"),
        }
    }

    pub(super) fn until(app: &mut App, rx: &mpsc::Receiver<UserEvent>, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(app) {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("actual worker must wake actual App within five seconds");
            worker_event(app, event);
            if app.wrap.cursor_damage.is_some() {
                paint(app);
            }
        }
    }

    fn sync(app: &mut App, rx: &mpsc::Receiver<UserEvent>, context: WrapHostContext) -> WrapHostSync {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match app.wrap_sync(context) {
                Ok(sync) => return sync,
                Err(WrapError::Busy) => {
                    let event = rx
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .expect("retirement must wake busy synchronization");
                    worker_event(app, event);
                }
                Err(error) => panic!("unexpected synchronization failure: {error}"),
            }
        }
    }

    fn fill(app: &mut App, rx: &mpsc::Receiver<UserEvent>) -> Arc<Source> {
        let source = Source::capture(app, None);
        if app.wrap_page().is_none() {
            submit(app, source.clone());
            until(app, rx, |app| app.wrap_page().is_some());
        }
        source
    }

    fn stop(app: &mut App) {
        if let Some(stop) = app.wrap_stop() {
            assert!(stop.failure.is_none());
            std::thread::spawn(move || {
                settle_host(stop.ticket).unwrap();
                drop(stop.cursor_damage);
            })
            .join()
            .unwrap();
        }
    }

    pub(super) fn stop_live(app: &mut App) {
        let owner = app.wrap.workspace.take().expect("live manager");
        let host = app.wrap.shared.take().expect("live host");
        let ticket = match owner.stop(host) {
            Flow::Continue(ticket) => ticket,
            _ => panic!("same host must transfer"),
        };
        let receipt = std::thread::spawn(move || settle_workspace(ticket)).join().unwrap().unwrap();
        assert!(matches!(app.view.acknowledge_wrap_settled(receipt), Flow::Continue(())));
        assert!(app.view.wrap_cleanup_ready());
    }

    // SOURCE ONLY: ROOT owns fail-first proof of foreign receipt preservation.
    // Document transport binding controls live in document_ui's real fixtures.
    #[test]
    fn foreign_wrap_receipt_returns_whole_and_blocks_original_app_cleanup() {
        let (mut app, _rx) = host("original", 4, 3);
        app.wrap.workspace = Some(WorkspaceWrap::new(&mut app.view, app.wrap.shared.as_ref().unwrap()).unwrap());
        let (mut foreign, _foreign_rx) = host("foreign", 4, 3);
        let owner = WorkspaceWrap::new(&mut foreign.view, foreign.wrap.shared.as_ref().unwrap()).unwrap();
        let host = foreign.wrap.shared.take().unwrap();
        let ticket = match owner.stop(host) {
            Flow::Continue(ticket) => ticket,
            _ => panic!("matching foreign owner must transfer"),
        };
        let receipt = std::thread::spawn(move || settle_workspace(ticket)).join().unwrap().unwrap();
        let receipt = match app.view.accept_wrap_settlement(Ok(receipt)) {
            Flow::Break(receipt) => receipt,
            _ => panic!("foreign receipt must return its complete original owner"),
        };
        assert!(!app.view.wrap_cleanup_ready());
        assert!(!app.wrap_shutdown_ready());
        assert!(matches!(foreign.view.accept_wrap_settlement(receipt), Flow::Continue(_)));
        assert!(foreign.view.wrap_cleanup_ready());
        stop_live(&mut app);
    }

    #[test]
    fn real_app_narrow_reflow_unicode_hit_selection_and_exact_affinity() {
        let (mut app, rx) = host("a界e\u{301}\txyz\nsecond", 4, 3);
        let source = fill(&mut app, &rx);
        let page = app.wrap_page().unwrap();
        assert!(page.rows()[1].continuation);
        let wide = page.atoms(0).iter().find(|atom| atom.text() == "界").unwrap();
        let wide_source = wide.source.clone();
        assert_eq!(app.wrap_hit_test(0, usize::from(wide.cells.start) + 1).unwrap().byte, wide_source.start);
        assert_eq!(app.wrap_selection_cells(0, wide_source.clone()).collect::<Vec<_>>(), vec![wide.cells.clone()]);
        let edge = page.rows()[0].source_coverage.end;
        assert_eq!(app.wrap_caret(edge, CaretAffinity::Upstream).unwrap().row, 0);
        assert_eq!(app.wrap_caret(edge, CaretAffinity::Downstream).unwrap().row, 1);
        let reads = source.reads.load(Ordering::Acquire);
        paint(&mut app);
        assert_eq!(source.reads.load(Ordering::Acquire), reads, "paint/hit/selection did no source read");

        let old = app.wrap.context.unwrap();
        geometry(&mut app, 7, 3);
        let mut changed = old;
        changed.key.layout_generation += 1;
        sync(&mut app, &rx, changed);
        assert!(app.wrap_page().is_none(), "old-width page cannot paint during reflow");
        assert!(!app.pending.full, "page reflow does not force a full-window present");
        assert_eq!(app.pending.rows, vec![0, 1, 2], "every visual page row is cleared");
        fill(&mut app, &rx);
        assert_eq!(app.wrap_page().unwrap().key.geometry.columns, 7);
        stop(&mut app);
    }

    #[test]
    fn actual_worker_hold_preserves_accepted_motion_and_busy_edit_gate() {
        let (mut app, rx) = host("abcdefghijklmno", 3, 3);
        fill(&mut app, &rx);
        paint(&mut app);
        assert!(app.wrap_navigate("motion.pageDown", 1, true));
        let (entered, held) = mpsc::sync_channel(1);
        let gate = Arc::new(Gate { entered, release: Mutex::new(false), changed: Condvar::new() });
        let source = Source::capture(&app, Some(gate.clone()));
        let before = app.view.editor().unwrap().primary_cursor().clone();
        let revision = app.view.editor().unwrap().document().revision();
        submit(&mut app, source);
        held.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!app.wrap_mutation_allowed());
        assert_eq!(app.view.editor().unwrap().primary_cursor(), &before);
        assert_eq!(app.view.editor().unwrap().document().revision(), revision);
        assert!(app.wrap_navigate("motion.down", 1, false));
        assert_eq!(app.wrap.shared.as_ref().unwrap().pending_inputs(), 2);
        gate.open();
        until(&mut app, &rx, |app| app.wrap.shared.as_ref().unwrap().pending_inputs() == 1);
        assert_eq!(app.view.editor().unwrap().primary_cursor().anchor, before.anchor);
        assert!(app.view.editor().unwrap().primary_cursor().head > before.head);
        assert!(!app.wrap_mutation_allowed(), "second accepted movement remains queued");
        let next = Source::capture(&app, None);
        submit(&mut app, next);
        until(&mut app, &rx, |app| app.wrap.shared.as_ref().unwrap().pending_inputs() == 0);
        assert!(app.wrap_mutation_allowed());
        stop(&mut app);
    }

    #[test]
    fn stale_tab_worker_wake_never_publishes_or_edits_new_document() {
        let (mut app, rx) = host("old tab has wrapped source", 4, 3);
        let (entered, held) = mpsc::sync_channel(1);
        let gate = Arc::new(Gate { entered, release: Mutex::new(false), changed: Condvar::new() });
        let source = Source::capture(&app, Some(gate.clone()));
        submit(&mut app, source.clone());
        held.recv_timeout(Duration::from_secs(3)).unwrap();
        let old = app.view.active_id();
        app.view.file_command("file.new").unwrap();
        assert_ne!(app.view.active_id(), old);
        assert!(app.wrap_page().is_none(), "cheap fence hides stale page before sync");
        let before = app.view.editor().unwrap().primary_cursor().clone();
        gate.open();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(UserEvent::WrapReady) => {
                    app.wrap_ready();
                    break;
                }
                Ok(_) => {}
                Err(error) => panic!("stale worker never woke: {error}"),
            }
        }
        assert!(app.wrap_page().is_none());
        assert_eq!(app.view.editor().unwrap().primary_cursor(), &before);
        let next = context(&app);
        sync(&mut app, &rx, next);
        fill(&mut app, &rx);
        assert_eq!(app.wrap_page().unwrap().key.source.document_id, app.view.active_id().0);
        stop(&mut app);
    }

    #[test]
    fn long_cluster_opaque_coverage_never_authorizes_syntax_or_interior_hit() {
        let directory = crate::test_support::directory("kwil-wrap-ui-opaque").unwrap();
        let path = directory.join("cluster.txt");
        let text = format!("a{} tail", "\u{301}".repeat(4096));
        std::fs::write(&path, text.as_bytes()).unwrap();
        let (mut app, rx) = host(&text, 1, 3);
        let source = fill(&mut app, &rx);
        let opaque = app.wrap_page().unwrap().atoms(0).iter().find(|atom| atom.kind == AtomKind::Opaque).unwrap();
        let coverage = opaque.source.clone();
        assert!(coverage.end - coverage.start > 256);
        assert_eq!(app.wrap_hit_test(0, 0).unwrap().byte, coverage.start);
        assert!(app.wrap_caret(coverage.start + 1, CaretAffinity::Downstream).is_none());
        assert!(
            app.wrap_syntax_windows().iter().all(|window| window.end <= coverage.start || window.start >= coverage.end)
        );
        assert!(app.wrap_check_syntax_request(coverage.clone(), 0).is_err());
        assert!(app.wrap_check_syntax_request(coverage.start..coverage.start + 1, 1).is_err());
        let reads = source.reads.load(Ordering::Acquire);
        paint(&mut app);
        assert_eq!(source.reads.load(Ordering::Acquire), reads);
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes(), "fixture bytes are preserved");
        stop(&mut app);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn scrolling_inside_one_logical_line_keeps_copy_damage_and_no_idle_frame() {
        let (mut app, rx) = host("abcdefghijklmnopqrstuvwx", 4, 3);
        fill(&mut app, &rx);
        paint(&mut app);
        assert!(app.wrap_wheel(1, 0));
        let source = Source::capture(&app, None);
        submit(&mut app, source.clone());
        until(&mut app, &rx, |app| app.wrap.shared.as_ref().unwrap().pending_inputs() == 0);
        assert!(!app.pending.full);
        assert_eq!(app.pending.scroll, 1);
        assert_eq!(app.pending.rows, vec![2]);
        assert!(app.wrap_page().unwrap().rows().iter().all(|row| row.logical_line == 0));
        paint(&mut app);
        let reads = source.reads.load(Ordering::Acquire);
        app.wrap_ready();
        assert_eq!(app.pending, Damage::default(), "empty drain requests no idle frame");
        assert_eq!(source.reads.load(Ordering::Acquire), reads);
        stop(&mut app);
    }

    #[test]
    fn stale_source_refusal_returns_exact_arc_and_disabled_wrap_starts_no_worker() {
        let (mut app, rx) = host("same source", 4, 3);
        fill(&mut app, &rx);
        let wrong: Arc<dyn WrapSource> = Arc::new(SnapshotSource::new(
            SourceIdentity { revision: u64::MAX, ..app.wrap.context.unwrap().key.source },
            app.view.editor().unwrap().document().snapshot(),
        ));
        let original = wrong.clone();
        app.wrap_fill(TopAnchor::default()).unwrap();
        let refusal = match app.wrap_drive(wrong) {
            Flow::Break(refusal) => refusal,
            _ => panic!("expected stale refusal"),
        };
        assert!(Arc::ptr_eq(refusal.owner.source(), &original));
        drop(refusal); // test-owned immutable source, no document cleanup authority
        stop(&mut app);

        let (mut disabled, _) = crate::search_ui::host_dispatch_tests::host("disabled");
        geometry(&mut disabled, 4, 3);
        let sync = disabled.wrap_sync(context(&disabled)).unwrap();
        assert_eq!(sync.availability, WrapHostAvailability::Disabled);
        assert!(disabled.wrap.shared.is_none());
        assert!(!disabled.wrap_navigate("motion.down", 1, false));
    }

    #[test]
    fn actual_app_pointer_extends_unicode_selection_and_paints_only_prepared_cells() {
        let (mut app, rx) = host("界xyz", 4, 3);
        fill(&mut app, &rx);
        paint(&mut app);
        let body = app.body_area();
        let text_x = app.text_start_px(8);
        app.pointer = (body.x + text_x + 2 * 8, body.y + 1);
        assert!(app.wrap_pointer(true));
        assert!(app.wrap_mutation_allowed(), "the page on screen answers, without the worker");
        assert_eq!((app.pending.rows.clone(), app.pending.scroll, app.pending.full), (vec![0], 0, false));
        paint(&mut app);
        assert_eq!(app.view.editor().unwrap().primary_cursor().anchor, 0);
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, "界".len() as u64);
        let theme = &theme_ui::chrome();
        let selected = crate::canvas::blend(
            theme_ui::rgb(theme, UiRole::LineHighlight),
            theme_ui::rgb(theme, UiRole::Selection),
            SELECTION_BLEND,
        );
        assert_eq!(app.body_pixels[text_x], selected);
        assert_eq!(app.body_pixels[text_x + 8], selected, "both wide-glyph cells selected");
        assert_eq!(app.wrap_damage_source(0..3).rows, vec![0]);
        stop(&mut app);
    }

    /// Let the worker answer everything that was asked of it.
    fn settle(app: &mut App, rx: &mpsc::Receiver<UserEvent>) {
        let asked = |app: &App| app.wrap.shared.as_ref().unwrap().pending_inputs();
        loop {
            if !app.wrap_live() {
                let current = context(app);
                sync(app, rx, current);
            }
            if !app.wrap_waiting() && asked(app) == 0 {
                break;
            }
            let before = asked(app);
            let source = Source::capture(app, None);
            drop(app.wrap_drive(source));
            let answered = |app: &App| !app.wrap_waiting() && asked(app) == 0 || asked(app) < before;
            until(app, rx, |app| !app.wrap_live() || answered(app));
        }
    }
    /// 40 lines, and a drag from the first one to below the text.
    fn dragged_below(shift: bool) -> (App, mpsc::Receiver<UserEvent>) {
        let text = (0..40).map(|n| format!("line {n:02} is long")).collect::<Vec<_>>().join("\n");
        let (mut app, rx) = host(&text, 8, 4);
        fill(&mut app, &rx);
        let body = app.body_area();
        app.pointer = (body.x + app.text_start_px(8) + 1, body.y + 1);
        app.text_drag = crate::mouse_ui::TextDrag::at(app.pointer);
        app.selecting = true;
        app.mods = if shift { ModifiersState::SHIFT } else { ModifiersState::empty() };
        app.pointer.1 = body.y + body.height + 1;
        app.text_extend();
        settle(&mut app, &rx);
        (app, rx)
    }
    fn cursor(app: &App) -> kwil_view_model::Cursor {
        app.view.editor().unwrap().primary_cursor().clone()
    }

    #[test]
    fn a_drag_scrolls_wrapped_rows_with_and_without_shift() {
        for shift in [false, true] {
            let (mut app, rx) = dragged_below(shift);
            let mut now = Instant::now();
            for _ in 0..3 {
                let before = cursor(&app);
                app.edge_scroll(now);
                now += Duration::from_secs(1);
                app.edge_scroll(now);
                settle(&mut app, &rx);
                assert!(cursor(&app).anchor == 0 && cursor(&app).head > before.head, "Shift {shift}: {before:?}");
            }
            app.selecting = false;
            app.mods = ModifiersState::empty();
            app.edge_scroll(now);
            assert!(app.edge_scroll_at.is_none(), "no timer without a drag");
            assert!(app.wrap_navigate("motion.up", 1, false));
            settle(&mut app, &rx);
            assert!(cursor(&app).is_caret(), "Shift {shift}: the drag is over, {:?}", cursor(&app));
            stop(&mut app);
        }
    }

    #[test]
    fn a_wrapped_drag_takes_one_step_at_a_time_and_ends_with_the_release() {
        let (mut app, rx) = dragged_below(false);
        let selected = cursor(&app);
        let shown = |app: &App| app.wrap_page().unwrap().anchor.source_byte;
        let top = shown(&app);
        let mut now = Instant::now();
        for _ in 0..6 {
            app.edge_scroll(now);
            now += Duration::from_secs(1);
        }
        let asked = |app: &App| app.wrap.shared.as_ref().unwrap().pending_inputs();
        assert_eq!((asked(&app), app.edge_scroll_at), (1, None), "the next step waits for this page, without a timer");
        app.pointer.1 += 1;
        app.text_extend();
        assert_eq!(app.view.notice(), "");
        app.text_release();
        app.edge_scroll(now);
        settle(&mut app, &rx);
        assert_eq!((cursor(&app), app.view.notice()), (selected, ""), "nothing is selected after the release");
        assert_eq!(shown(&app), top, "and the page stays");
        assert!(app.wrap_wheel(1, 0));
        settle(&mut app, &rx);
        assert!(shown(&app) > top, "the wheel still scrolls");
        stop(&mut app);
    }

    #[test]
    fn a_quick_rectangle_is_there_when_its_page_arrives() {
        let (mut app, rx) = host(&"0123456\n".repeat(20), 10, 6);
        fill(&mut app, &rx);
        let body = app.body_area();
        let at =
            |app: &App, row: usize, cell: usize| (body.x + app.text_start_px(8) + cell * 8 + 1, body.y + row * 16 + 1);
        app.pointer = at(&app, 1, 1);
        app.box_press();
        // The added cursor needs a new page. The button is up before it arrives.
        app.wrap_sync(context(&app)).unwrap();
        app.pointer = at(&app, 4, 3);
        app.text_drag_to();
        app.text_release();
        app.pointer = (0, 0);
        let source = Source::capture(&app, None);
        drop(app.wrap_drive(source));
        until(&mut app, &rx, |app| app.view.editor().unwrap().cursors().len() == 4);
        let cursors = app.view.editor().unwrap().cursors().to_vec();
        assert_eq!((cursors[0].anchor, cursors[3].head), (9, 35), "the last place of the drag counts");
        let current = context(&app);
        sync(&mut app, &rx, current);
        fill(&mut app, &rx);
        stop(&mut app);
    }

    #[test]
    fn alt_drag_and_the_aids_work_on_wrapped_rows() {
        let (mut app, rx) = host("a {\n    word bb word\n}\nxy", 10, 6);
        fill(&mut app, &rx);
        app.box_drag = None;
        let at = |app: &mut App, row: usize, cell: usize| {
            let body = app.body_area();
            app.pointer = (body.x + app.text_start_px(8) + cell * 8 + 1, body.y + row * 16 + 1);
        };
        let word = app.wrap_page().unwrap().atoms(2).iter().find(|atom| atom.source.start == 16).unwrap().cells.start;
        at(&mut app, 2, usize::from(word));
        app.box_press();
        let heads = |app: &App| app.view.editor().unwrap().cursors().iter().map(|c| c.head).collect::<Vec<_>>();
        assert_eq!(heads(&app), [0, 16], "Alt+click on a continuation row");
        let current = context(&app);
        sync(&mut app, &rx, current);
        fill(&mut app, &rx);
        at(&mut app, 4, 1);
        // The rectangle follows once the page is ready.
        app.box_drag.as_mut().unwrap().pointer = Some(app.pointer);
        app.box_follow();
        let second = app.view.editor().unwrap().primary_index();
        assert_eq!((heads(&app).len(), heads(&app)[1..].to_vec(), second), (3, vec![22, 24], 2));
        assert!((14..17).contains(&heads(&app)[0]), "the rectangle starts on the continuation row");
        let cursor = kwil_view_model::Cursor { anchor: 8, head: 12, desired_column: None };
        app.view.editor_mut().unwrap().set_cursors(vec![cursor], 0).unwrap();
        let current = context(&app);
        sync(&mut app, &rx, current);
        fill(&mut app, &rx);
        app.sync_aids(0);
        let aids = |row: usize| app.aids.row(row).cloned().unwrap_or_default();
        assert_eq!((aids(1).guides.levels, aids(2).guides.levels), (1, 0));
        assert_eq!((aids(1).occurrences.len(), aids(2).occurrences.len()), (1, 1));
        stop(&mut app);
    }

    #[test]
    fn closing_pairs_and_text_commands_work_on_wrapped_rows() {
        let (mut app, rx) = host("bb aa\ncc dd aa\n", 5, 5);
        fill(&mut app, &rx);
        let step = |app: &mut App, cursors: &[(u64, u64)], action: input::Action| {
            let cursors = cursors
                .iter()
                .map(|&(anchor, head)| kwil_view_model::Cursor { anchor, head, desired_column: None })
                .collect();
            app.view.editor_mut().unwrap().set_cursors(cursors, 0).unwrap();
            let current = context(app);
            sync(app, &rx, current);
            fill(app, &rx);
            app.edit(action);
            let mut bytes = Vec::new();
            app.view.editor().unwrap().document().snapshot().write_to(&mut bytes).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        // Behind both `aa`; the second one stands on the third row.
        let typed = step(&mut app, &[(5, 5), (14, 14)], input::Action::Text("(".into()));
        assert_eq!(typed, "bb aa()\ncc dd aa()\n");
        let upper = step(&mut app, &[(3, 5), (14, 16)], input::Action::Command("edit.upperCase"));
        assert_eq!(upper, "bb AA()\ncc dd AA()\n");
        let sorted = step(&mut app, &[(0, 0)], input::Action::Command("edit.sortLinesDescending"));
        assert_eq!(sorted, "cc dd AA()\nbb AA()\n");
        let inserted = step(&mut app, &[(7, 7)], input::Action::Command("edit.insertLineBelow"));
        assert_eq!(inserted, "cc dd AA()\n\nbb AA()\n");
        step(&mut app, &[(7, 7)], input::Action::Command("edit.selectAllMatches"));
        let editor = app.view.editor().unwrap();
        let places: Vec<_> = editor.cursors().iter().map(|cursor| cursor.selection()).collect();
        assert_eq!(places, [6..8, 15..17]);
        stop(&mut app);
    }

    #[test]
    fn markdown_split_uses_actual_text_width_and_preview_excludes_wrap_body() {
        let (mut app, rx) = host("# Markdown\nparagraph", 20, 3);
        app.view.editor_mut().unwrap().set_language(Some("markdown".into()));
        fill(&mut app, &rx);
        let full = app.wrap_page().unwrap().key.geometry.columns;
        assert!(app.dispatch_markdown("view.markdownSplit"));
        // Exercise the shared wait dispatcher with a real Markdown completion
        // on every run, even when wrap retirement happens to finish first.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("split preview worker completion");
            let markdown = matches!(&event, UserEvent::MarkdownReady(_));
            worker_event(&mut app, event);
            if markdown {
                break;
            }
        }
        let mut split = app.wrap.context.unwrap();
        split.key.layout_generation += 1;
        sync(&mut app, &rx, split);
        assert!(app.wrap_owns_text());
        assert!(app.wrap.context.unwrap().key.geometry.columns < full);
        assert_eq!(u64::from(app.wrap.context.unwrap().key.geometry.columns), app.columns());
        assert!(app.dispatch_markdown("view.markdownPreview"));
        let preview = app.wrap.context.unwrap();
        let sync = sync(&mut app, &rx, preview);
        assert_eq!(sync.availability, WrapHostAvailability::BodyOwned(BodyOwner::MarkdownPreview));
        assert!(!app.wrap_owns_text());
        assert!(app.wrap_page().is_none());
        assert!(!app.wrap_pointer(false));
        assert!(!app.wrap_wheel(1, 0));
        assert!(!app.wrap_paint_row(0, &[]));
        stop(&mut app);
    }

    #[test]
    fn full_fifo_refuses_only_newest_app_input_and_escape_cancels_explicitly() {
        let (mut app, rx) = host("abcdefgh", 2, 3);
        fill(&mut app, &rx);
        // The first steps stay on the page and are done at once.
        assert!(app.wrap_navigate("motion.down", 2, false));
        assert_eq!(app.wrap.shared.as_ref().unwrap().pending_inputs(), 0);
        let current = context(&app);
        sync(&mut app, &rx, current);
        for _ in 0..kwil_view_model::wrap_session::RELATIVE_CAPACITY {
            assert!(app.wrap_navigate("motion.down", 1, false));
        }
        let accepted = app.wrap.shared.as_ref().unwrap().pending_inputs();
        assert!(app.wrap_navigate("motion.up", 1, false));
        assert_eq!(app.wrap.shared.as_ref().unwrap().pending_inputs(), accepted);
        assert_eq!(app.view.notice(), "Still wrapping the text; try again in a moment");
        assert!(!app.wrap_mutation_allowed());
        assert!(app.wrap_cancel());
        assert_eq!(app.wrap.shared.as_ref().unwrap().pending_inputs(), 0);
        assert!(app.wrap_mutation_allowed());
        stop(&mut app);
    }

    #[test]
    fn short_eof_page_clears_exposed_blank_row_after_scroll_copy() {
        let (mut app, rx) = host("abcdefghijklmnopq", 4, 4);
        fill(&mut app, &rx);
        paint(&mut app);
        for step in 0..2 {
            if step == 1 {
                let stride = app.body_area().width;
                let start = 3 * app.ch() * stride + GUTTER_COLS * 8;
                // Distinct retained pixels make failure to clear observable
                // without reading a system font or creating a native window.
                app.body_pixels[start..start + 4 * 8].fill(0xabcdef);
            }
            assert!(app.wrap_wheel(1, 0));
            let source = Source::capture(&app, None);
            submit(&mut app, source);
            until(&mut app, &rx, |app| app.wrap.shared.as_ref().unwrap().pending_inputs() == 0);
            assert!(!app.pending.full);
            assert_eq!(app.pending.scroll, 1);
            assert!(app.pending.rows.contains(&3), "blank exposed row is damage even when page has fewer rows");
            paint(&mut app);
        }
        assert_eq!(app.wrap_page().unwrap().rows().len(), 3);
        let stride = app.body_area().width;
        let blank = 3 * app.ch() * stride + GUTTER_COLS * 8;
        assert_eq!(app.body_pixels[blank], bg());
        stop(&mut app);
    }

    #[test]
    fn prepared_atom_ascii_uses_the_installed_editor_font_tiles() {
        let (mut app, rx) = crate::search_ui::host_dispatch_tests::host("ABCD");
        app.settings.editor.word_wrap = true;
        app.view.set_editor_settings(&app.settings);
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        assert!(!app.wrap.manual_injection);
        let (ready, loaded) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let _ = ready.send(Font::load_named(14.0, "monospace"));
        });
        let font =
            loaded.recv_timeout(Duration::from_secs(5)).unwrap().expect("GUI test needs its supported monospace face");
        worker.join().unwrap();
        let (cw, ch, generation) = (font.cw, font.ch, font.generation);
        app.font = Some(font);
        let text_x = app.text_start_px(cw);
        app.size = (text_x + 4 * cw + app.ui.bar, app.ui.menu + app.ui.tabs + app.ui.status + app.ui.bar + 3 * ch);
        let body = app.body_area();
        app.body_pixels.resize(body.width * body.height, 0);
        app.wrap_sync_live();
        app.wrap_lend_source();
        until(&mut app, &rx, |app| app.wrap_page().is_some());
        assert!(app.wrap.workspace.is_some());
        let expected_bg = theme_ui::rgb(&theme_ui::chrome(), UiRole::LineHighlight);
        let expected = app.font.as_mut().unwrap().tile(b'B', fg(), expected_bg).to_vec();
        paint(&mut app);
        for y in 0..ch {
            let start = y * body.width + text_x + cw;
            assert_eq!(&app.body_pixels[start..start + cw], &expected[y * cw..(y + 1) * cw]);
        }
        assert_eq!(app.font.as_ref().unwrap().generation, generation);
        assert_eq!(app.wrap_page().unwrap().key.geometry.font_generation, generation);
        assert_eq!(app.view.body_policy(), kwil_view_model::ViewBodyPolicy::Prepared);
        stop_live(&mut app);
    }

    #[test]
    fn actual_key_dispatch_distinguishes_vim_logical_j_from_counted_visual_gj() {
        let (mut app, rx) = crate::search_ui::host_dispatch_tests::host("abcdefghijkl\nXY");
        app.settings.editor.word_wrap = true;
        app.settings.keymap = kwil_core_commands::Preset::Vim;
        assert!(!app.wrap.manual_injection);
        app.view.set_editor_settings(&app.settings);
        geometry(&mut app, 3, 3);
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.keys = Some(kwil_core_commands::keymap::KeymapEngine::new(app.settings.keymap, &[]).unwrap());
        app.wrap_sync_live();
        app.wrap_lend_source();
        until(&mut app, &rx, |app| app.wrap_page().is_some());
        paint(&mut app);
        let press = |app: &mut App, value: &str| {
            app.key_after_settings(
                None,
                &HostKey { logical_key: Key::Character(value.into()), text: None, repeat: false },
            );
        };
        press(&mut app, "j");
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 13, "plain Vim j keeps logical line semantics");
        app.view.editor_mut().unwrap().set_cursors(vec![kwil_view_model::Cursor::caret(0)], 0).unwrap();
        app.wrap_sync_live();
        app.keep_caret_visible();
        app.wrap_lend_source();
        until(&mut app, &rx, |app| app.wrap_page().is_some());
        for key in ["2", "g", "j"] {
            press(&mut app, key);
        }
        until(&mut app, &rx, |app| app.wrap.shared.as_ref().unwrap().pending_inputs() == 0);
        assert_eq!(app.view.editor().unwrap().primary_cursor().head, 6, "counted gj follows prepared rows");
        assert_eq!(app.view.body_policy(), kwil_view_model::ViewBodyPolicy::Prepared);
        assert!(app.view.line(0).is_none());
        stop_live(&mut app);
    }
}
