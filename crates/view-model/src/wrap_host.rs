//! Shared normal-text wrap coordinator (decision 0003).
//!
//! Frontends call `sync` before borrowing a page or routing input, then `drain`
//! on a worker wake and `drive` only when `needs_source` is true. `drive` takes
//! an already admitted immutable source from Workspace: it never creates a
//! snapshot, reads source bytes, or starts another worker. Refusal returns the
//! complete owner. Relative input is scalar FIFO; fill/reveal is latest state.
//!
//! The page on screen answers what it can: `hit`, `answer_steps` and cursor
//! changes made elsewhere (`sync`) need no worker, and `take_changed` says which
//! rows look different. After an edit `page` is None until the new one arrives;
//! while `keeps_rows` is true the frontend leaves the old rows on screen.
//!
//! ROOT owns module exports, View/Workspace/highlight wiring and validation.
//! Export with `pub mod wrap_host;` in view-model/lib.rs. The source-only test
//! module is nested here; do not add a second top-level wrap_host_tests module.
//! Shutdown transfers the exact worker/display owners to an off-UI ticket;
//! document cleanup follows successful settlement, never UI destruction.
//! Retained drain/refusal owners (including their reserved permits) settle on
//! that lane BEFORE waiting on the worker ticket; otherwise they block stop.
use crate::{
    Damage, Editor,
    editor::visual::{ChargedDamage, PreparedVisualCommit, VisualEditorState},
    hex_session::Representation,
    visual_rows::*,
    wrap_session::*,
};
use std::{
    fmt,
    mem::size_of,
    ops::{ControlFlow, Range},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapHostContext {
    /// The existing word-wrap setting; this API adds no settings or defaults.
    pub enabled: bool,
    pub key: LayoutKey,
    /// Advance on path replacement/Save As, even if bytes did not change.
    pub path_generation: u64,
    /// Advance for external cursor/selection changes, including same-byte ones.
    pub cursor_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrapHostAvailability {
    Ready,
    Disabled,
    BodyOwned(BodyOwner),
    EditorUnavailable,
    EmptyGeometry,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapHostSync {
    pub availability: WrapHostAvailability,
    pub cancelled: Option<CancelledInputs>,
    pub needs_source: bool,
}

#[derive(Debug)]
pub enum WrapHostInputError {
    Wrap(WrapError),
    Queue(QueueError),
}

/// One source owner, with optional already-constructed request metadata.
/// Splitting the request moves its fields; refusal allocates and clones nothing.
pub struct WrapHostSourceOwner {
    source: Arc<dyn WrapSource>,
    request: Option<WrapHostRequestParts>,
}
struct WrapHostRequestParts {
    fence: NavigationFence,
    anchor: TopAnchor,
    intent: LayoutIntent,
}
impl WrapHostSourceOwner {
    pub fn from_source(source: Arc<dyn WrapSource>) -> Self {
        Self { source, request: None }
    }
    pub fn from_request(request: WrapRequest) -> Self {
        let WrapRequest { fence, source, anchor, intent } = request;
        Self { source, request: Some(WrapHostRequestParts { fence, anchor, intent }) }
    }
    pub fn source(&self) -> &Arc<dyn WrapSource> {
        &self.source
    }
    /// Extract only a source-only refusal. A request returns its COMPLETE owner
    /// unchanged, so cursor storage cannot be dropped while extracting an Arc.
    pub fn into_source(self) -> ControlFlow<Self, Arc<dyn WrapSource>> {
        match self {
            Self { source, request: None } => ControlFlow::Continue(source),
            owner => ControlFlow::Break(owner),
        }
    }
    /// Reconstruct the exact request, including its existing cursor allocation.
    /// A source-only refusal is returned intact; no request fields are invented.
    pub fn into_request(self) -> ControlFlow<Self, WrapRequest> {
        match self {
            Self { source, request: Some(parts) } => ControlFlow::Continue(WrapRequest {
                fence: parts.fence,
                source,
                anchor: parts.anchor,
                intent: parts.intent,
            }),
            owner => ControlFlow::Break(owner),
        }
    }
    pub fn into_retired(self) -> RetiredOwner {
        match self.request {
            None => RetiredOwner::Source(self.source),
            Some(parts) => RetiredOwner::Request(WrapRequest {
                fence: parts.fence,
                source: self.source,
                anchor: parts.anchor,
                intent: parts.intent,
            }),
        }
    }
}
impl fmt::Debug for WrapHostSourceOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WrapHostSourceOwner")
            .field("request_fence", &self.request.as_ref().map(|parts| parts.fence))
            .finish_non_exhaustive()
    }
}
pub struct WrapHostSourceRefusal {
    pub owner: WrapHostSourceOwner,
    pub error: WrapError,
}
impl fmt::Debug for WrapHostSourceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WrapHostSourceRefusal").field("error", &self.error).finish_non_exhaustive()
    }
}

/// Inline, fixed-size damage; no detached Vec can outlive its accounting.
pub struct WrapHostDamage {
    pub full: bool,
    pub scroll: i64,
    rows: [bool; MAX_ROWS],
    length: usize,
}
impl WrapHostDamage {
    pub fn changed_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows[..self.length].iter().enumerate().filter_map(|(row, changed)| changed.then_some(row))
    }
    fn between(next: PageView<'_>, previous: Option<PageView<'_>>) -> Self {
        let length = usize::from(next.page.key.geometry.rows);
        let copy = previous.and_then(|previous| Some((previous, next.scroll_from(&previous)?)));
        let mut damage = Self { full: copy.is_none(), scroll: 0, rows: [false; MAX_ROWS], length };
        match copy {
            Some((previous, scroll)) => {
                damage.scroll = scroll;
                next.rows_to_paint(&previous, scroll).for_each(|row| damage.rows[row] = true);
            }
            None => damage.rows[..length].fill(true),
        }
        damage
    }
    fn of(damage: &Damage, length: usize) -> Self {
        let mut rows = [false; MAX_ROWS];
        damage.rows.iter().for_each(|row| rows[*row] = true);
        Self { full: damage.full, scroll: damage.scroll, rows, length }
    }
}
pub struct WrapHostPublication {
    pub damage: WrapHostDamage,
    /// Preserve this wrapper if the frontend queues damage for later painting.
    pub cursor_damage: Option<ChargedDamage>,
    pub relative_id: Option<u64>,
    pub fence: NavigationFence,
}
#[derive(Default)]
pub struct WrapHostUpdate {
    pub publication: Option<WrapHostPublication>,
    pub progress: Option<LayoutProgress>,
    /// Worker/precommit failure is explicit; accepted relative input stays put.
    pub failure: Option<WrapError>,
}

/// Exceptional closed-permit ownership is returned, never dropped on the UI.
#[must_use = "retain exact owners and settle them off UI before document cleanup"]
pub struct WrapHostDrainFailure {
    pub error: WrapError,
    /// A commit may have succeeded before terminal source retirement failed.
    /// Preserve its damage charge and publication receipt with these owners.
    pub update: WrapHostUpdate,
    pub owner: Option<RetiredOwner>,
    pub permit: Option<RetirementPermit>,
    pub prepared: Option<PreparedVisualCommit>,
}
impl fmt::Debug for WrapHostDrainFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WrapHostDrainFailure").field("error", &self.error).finish_non_exhaustive()
    }
}

/// The page that is wanted next: where it starts, and what it has to show.
#[derive(Clone, Copy)]
struct Desired {
    top: PageTop,
    reveal: Option<SourcePoint>,
    fence: NavigationFence,
    submitted: bool,
    failed: bool,
}
#[derive(Clone, Copy)]
struct ActiveRelative {
    id: u64,
    fence: NavigationFence,
}

pub struct WrapHost {
    workspace_identity: u64,
    workspace_owner: AtomicU64,
    session: WrapSession,
    display: Option<Box<VisualEditorState>>,
    context: Option<WrapHostContext>,
    availability: WrapHostAvailability,
    desired: Option<Desired>,
    active: Option<ActiveRelative>,
    next_generation: u64,
    terminal: bool,
    refresh: bool,
    /// Where the next page starts if nothing else is asked for.
    top: PageTop,
    /// Rows of the page on screen whose cursors look different now.
    changed: Option<WrapHostDamage>,
    pending_cancelled: Option<CancelledInputs>,
    _charge: AllocationCharge,
}

/// A registration claim is provisional until Workspace publishes its matching
/// obligation. Failed admission releases only this claim, never another owner.
pub(crate) struct WorkspaceClaim<'a> {
    host: &'a WrapHost,
    owner: u64,
    committed: bool,
}
impl WorkspaceClaim<'_> {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}
impl Drop for WorkspaceClaim<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.host.workspace_owner.compare_exchange(self.owner, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

impl WrapHost {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> WrapResult<Self> {
        Self::with_budget(AllocationBudget::default(), wake)
    }
    pub fn with_budget(budget: AllocationBudget, wake: impl Fn() + Send + Sync + 'static) -> WrapResult<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let workspace_identity = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| value.checked_add(1))
            .map_err(|_| WrapError::Admission("wrap host identity exhausted"))?;
        // Fixed scratch covers stack/Box transfers, including refused results.
        let charge = budget.reserve(
            size_of::<Self>()
                + size_of::<WrapHostSettlementTicket>()
                + 2 * size_of::<ResolvedNavigation>()
                + size_of::<LayoutPage>()
                + size_of::<WorkspaceClaim<'_>>(),
        )?;
        let session = WrapSession::with_budget(budget, wake)?;
        Ok(Self {
            workspace_identity,
            workspace_owner: AtomicU64::new(0),
            session,
            display: None,
            context: None,
            availability: WrapHostAvailability::Disabled,
            desired: None,
            active: None,
            next_generation: 1,
            terminal: false,
            refresh: false,
            top: PageTop::Anchor(TopAnchor::default()),
            changed: None,
            pending_cancelled: None,
            _charge: charge,
        })
    }
    pub fn budget(&self) -> &AllocationBudget {
        self.session.budget()
    }
    pub(crate) fn workspace_identity(&self) -> u64 {
        self.workspace_identity
    }
    pub(crate) fn claim_workspace(&self, owner: u64) -> WrapResult<WorkspaceClaim<'_>> {
        if owner == 0 {
            return Err(WrapError::Invalid("zero workspace owner identity"));
        }
        self.workspace_owner
            .compare_exchange(0, owner, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| WrapError::Busy)?;
        Ok(WorkspaceClaim { host: self, owner, committed: false })
    }
    pub(crate) fn workspace_owned_by(&self, owner: u64) -> bool {
        owner != 0 && self.workspace_owner.load(Ordering::Acquire) == owner
    }
    /// Transfer the COMPLETE refused source/request to the existing fixed
    /// worker. Saturation/closure returns the same owner without allocation.
    pub fn retire_owner(&self, owner: RetiredOwner) -> ControlFlow<RetiredOwner, ()> {
        self.session.retire_owner(owner)
    }
    pub fn availability(&self) -> WrapHostAvailability {
        if self.terminal { WrapHostAvailability::Failed } else { self.availability }
    }
    pub fn pending_inputs(&self) -> usize {
        self.session.relative.len()
    }
    pub fn needs_source(&self) -> bool {
        self.availability == WrapHostAvailability::Ready
            && !self.terminal
            && !self.refresh
            && (self.relative_ready() || self.desired.is_some_and(|desired| !desired.submitted && !desired.failed))
    }
    /// A step starts from the page on screen, so it waits for the page after an
    /// edit first.
    fn relative_ready(&self) -> bool {
        self.active.is_none()
            && self.session.relative.mutation_gate() == MutationGate::RefusedPending
            && self.page().is_some()
    }
    fn generation(&mut self) -> WrapResult<u64> {
        let next = self.next_generation.checked_add(1).ok_or(WrapError::Admission("host generation exhausted"))?;
        let result = self.next_generation;
        self.next_generation = next;
        Ok(result)
    }
    fn current(&self) -> WrapResult<&VisualEditorState> {
        if self.availability != WrapHostAvailability::Ready || self.terminal || self.refresh {
            return Err(WrapError::Stale);
        }
        let state = self.display.as_deref().ok_or(WrapError::Busy)?;
        if self.context.is_none_or(|context| context.key != state.fence.key) {
            return Err(WrapError::Stale);
        }
        Ok(state)
    }
    fn editor_matches(state: &VisualEditorState, editor: &Editor) -> bool {
        editor.document().representation() == Representation::DecodedText
            && state.fence.key.source.source_epoch == editor.document().hex_source(0).epoch
            && state.fence.key.source.revision == editor.document().revision()
            && state.cursors.primary == editor.primary_index()
            && state.cursors.cursors().len() == editor.cursors().len()
            && state
                .cursors
                .cursors()
                .iter()
                .zip(editor.cursors())
                .all(|(display, actual)| display.anchor == actual.anchor && display.head == actual.head)
    }
    fn availability_for(context: WrapHostContext, editor: Option<&Editor>) -> WrapHostAvailability {
        if !context.enabled {
            return WrapHostAvailability::Disabled;
        }
        if context.key.body != BodyOwner::Text {
            return WrapHostAvailability::BodyOwned(context.key.body);
        }
        let Some(editor) = editor else { return WrapHostAvailability::EditorUnavailable };
        if editor.document().representation() != Representation::DecodedText {
            return WrapHostAvailability::BodyOwned(BodyOwner::Raw);
        }
        if context.key.geometry.is_empty() {
            return WrapHostAvailability::EmptyGeometry;
        }
        WrapHostAvailability::Ready
    }
    /// Cached identity/cursor metadata only. No line lookup, snapshot, or I/O.
    /// On retirement saturation the old owner stays here, hidden behind the new
    /// context fence; retry sync on the worker's retirement wake.
    pub fn sync(&mut self, editor: Option<&Editor>, context: WrapHostContext) -> WrapResult<WrapHostSync> {
        let mut availability = Self::availability_for(context, editor);
        if self.terminal {
            availability = WrapHostAvailability::Failed;
        }
        let changed = self.context != Some(context)
            || self.availability != availability
            || self.display.as_deref().zip(editor).is_some_and(|(state, editor)| !Self::editor_matches(state, editor));
        if changed && self.keep_page(editor, context, availability)? {
            return Ok(self.synced());
        }
        if changed {
            if self.context.is_none_or(|old| old.key.source != context.key.source) {
                self.top = PageTop::Anchor(TopAnchor {
                    source_byte: editor.map_or(0, |editor| editor.primary_cursor().head),
                    affinity: CaretAffinity::Downstream,
                    intra_row_offset: 0,
                });
            }
            let reason = match self.context {
                Some(old) if old.key.source.document_id != context.key.source.document_id => CancelReason::TabChanged,
                Some(old)
                    if old.key.geometry != context.key.geometry
                        || old.key.layout_generation != context.key.layout_generation =>
                {
                    CancelReason::GeometryChanged
                }
                _ if availability != WrapHostAvailability::Ready => CancelReason::BodyChanged,
                _ => CancelReason::SourceChanged,
            };
            self.context = Some(context);
            self.availability = availability;
            self.refresh = true;
            self.changed = None;
            let cancelled = self.cancel(reason);
            self.pending_cancelled = Some(cancelled);
        }
        context.key.geometry.validate()?;
        if self.refresh {
            if self.display.is_some() {
                let permit = self.session.reserve_retirement()?;
                if permit.publish(|| ((), self.display.take().map(RetiredOwner::DisplayState))).is_err() {
                    self.terminal = true;
                    self.availability = WrapHostAvailability::Failed;
                    return Err(WrapError::Closed);
                }
            }
            if availability == WrapHostAvailability::Ready {
                let editor = editor.ok_or(WrapError::Stale)?;
                let generation = self.generation()?;
                let fence = NavigationFence {
                    key: context.key,
                    cursor_set_generation: generation,
                    intent_generation: generation,
                };
                // Capture's header remains with its Box; charge the transient
                // stack-to-heap overlap BEFORE creating either owner.
                let _transfer = self.budget().reserve(size_of::<VisualEditorState>())?;
                let state = VisualEditorState::capture(editor, fence, self.budget())?;
                self.display = Some(Box::new(state));
                self.refresh = false;
            } else {
                self.refresh = false;
            }
        }
        // Whatever was cancelled in between, text without a page asks for one.
        if availability == WrapHostAvailability::Ready && self.page().is_none() && self.desired.is_none() {
            self.desire(self.top, None)?;
        }
        Ok(self.synced())
    }
    fn synced(&mut self) -> WrapHostSync {
        WrapHostSync {
            availability: self.availability,
            cancelled: self.pending_cancelled.take(),
            needs_source: self.needs_source(),
        }
    }
    /// The same text in the same window with other cursors keeps its page. The
    /// same document after an edit keeps it on screen until its successor
    /// arrives. False if the page has to go.
    fn keep_page(
        &mut self,
        editor: Option<&Editor>,
        context: WrapHostContext,
        availability: WrapHostAvailability,
    ) -> WrapResult<bool> {
        let ready = availability == WrapHostAvailability::Ready && self.availability == availability;
        let (Some(old), Some(editor)) = (self.context.filter(|_| ready && !self.refresh), editor) else {
            return Ok(false);
        };
        let mut edited = old.key;
        edited.source.revision = context.key.source.revision;
        let place = self
            .display
            .as_deref()
            .and_then(|state| state.page.as_ref())
            .and_then(|page| Some((page.rows().first()?.logical_line, page.top_offset)));
        if self.display.is_none()
            || edited != context.key
            || old.path_generation != context.path_generation
            || (old.key != context.key && place.is_none())
        {
            return Ok(false);
        }
        // Both owners are ready before anything changes; a refusal is retried.
        let cursors = VisualEditorState::capture_cursors(editor, self.budget())?;
        let generation = self.generation()?;
        self.context = Some(context);
        let state = self.display.as_deref_mut().expect("kept display");
        if old.key == context.key {
            if Self::editor_matches(state, editor) {
                return Ok(true);
            }
            if self.session.relative.moves() != 0 {
                // Their starting point is gone.
                self.active = None;
                self.pending_cancelled = Some(self.session.cancel_relative(CancelReason::SourceChanged));
            }
            self.set_cursors(cursors, generation);
            return Ok(true);
        }
        let (line, offset) = place.expect("checked page");
        let followed = state.main_cursor_on_screen();
        let before = state.replace_cursors(cursors);
        state.drawn.get_or_insert(before);
        state.fence =
            NavigationFence { key: context.key, cursor_set_generation: generation, intent_generation: generation };
        let reveal = SourcePoint { byte: editor.primary_cursor().head, affinity: CaretAffinity::Downstream };
        self.changed = None;
        let moves = self.session.relative.moves();
        let cancelled = self.cancel(CancelReason::SourceChanged);
        self.pending_cancelled = Some(CancelledInputs { records: moves, ..cancelled });
        self.top = PageTop::Line { line, offset };
        self.desire(self.top, followed.then_some(reveal))?;
        Ok(true)
    }
    /// Other cursors on the same text; notes the rows that show it.
    fn set_cursors(&mut self, cursors: CursorSet, generation: u64) {
        let state = self.display.as_deref_mut().expect("current display");
        state.fence.cursor_set_generation = generation;
        let before = state.replace_cursors(cursors);
        if state.drawn.is_some() {
            return; // an older page is on screen; the next one brings its rows
        }
        let Some(page) = &state.page else { return };
        let mut damage = WrapHostDamage::between(state.cursors.on(page), Some(before.on(page)));
        if let Some(earlier) = &self.changed {
            earlier.changed_rows().for_each(|row| damage.rows[row] = true);
        }
        self.changed = Some(damage);
    }
    /// Rows to paint again because of `hit`, `answer_steps` or `sync`.
    pub fn take_changed(&mut self) -> Option<WrapHostDamage> {
        self.changed.take()
    }
    fn desire(&mut self, top: PageTop, reveal: Option<SourcePoint>) -> WrapResult<()> {
        let current = self.current()?.fence;
        let generation = self.generation()?;
        self.desired = Some(Desired {
            top,
            reveal,
            fence: NavigationFence { intent_generation: generation, ..current },
            submitted: false,
            failed: false,
        });
        Ok(())
    }
    pub fn request_fill(&mut self, anchor: TopAnchor) -> WrapResult<()> {
        self.desire(PageTop::Anchor(anchor), None)
    }
    /// Show the main cursor, on the row where the page has it.
    pub fn reveal_cursor(&mut self) -> WrapResult<()> {
        let cursors = &self.current()?.cursors;
        let cursor = cursors.cursors()[cursors.primary];
        self.request_reveal(SourcePoint { byte: cursor.head, affinity: cursor.head_affinity })
    }
    /// What is on screen now: the current page, or the one before an edit until
    /// its successor arrives. Only for painting; its offsets may be old.
    pub fn on_screen(&self) -> Option<PageView<'_>> {
        self.current().ok()?.on_screen()
    }
    /// Show this point, moving the page by as little as needed.
    pub fn request_reveal(&mut self, point: SourcePoint) -> WrapResult<()> {
        let top = match (self.page(), self.desired) {
            (Some(page), None) if page.row_of(point).is_some() => return Ok(()),
            (Some(page), _) => PageTop::Anchor(page.anchor),
            (None, Some(desired)) if desired.reveal == Some(point) && !desired.failed => return Ok(()),
            (None, _) => self.top,
        };
        self.desire(top, Some(point))
    }
    fn enqueue(&mut self, kind: RelativeKind) -> Result<u64, WrapHostInputError> {
        let key = self.current().map_err(WrapHostInputError::Wrap)?.fence.key;
        self.session.relative.enqueue(RelativeInput { kind, key }).map_err(WrapHostInputError::Queue)
    }
    pub fn navigate(&mut self, motion: VisualMotion, count: u32, extend: bool) -> Result<u64, WrapHostInputError> {
        self.enqueue(RelativeKind::Move { motion, count, extend })
    }
    pub fn scroll(&mut self, delta: i64) -> Result<u64, WrapHostInputError> {
        self.enqueue(RelativeKind::Scroll(delta))
    }
    /// Put the main cursor where the page on screen shows it.
    pub fn hit(&mut self, editor: &mut Editor, row: usize, cell: usize, extend: bool) -> WrapResult<()> {
        let point = self.hit_test(row, cell).ok_or(WrapError::Busy)?;
        let state = self.current()?;
        let primary = state.cursors.cursors()[state.cursors.primary];
        let target = VisualCursor {
            anchor: if extend { primary.anchor } else { point.byte },
            head: point.byte,
            anchor_affinity: if extend { primary.anchor_affinity } else { point.affinity },
            head_affinity: point.affinity,
            desired_cell: None,
        };
        let targets = CursorSet::new(self.budget(), &[target], 0)?;
        if self.desired.is_some_and(|desired| desired.reveal.is_some()) {
            // It was on its way to show the cursor that this replaces.
            self.desired = None;
        }
        if self.session.relative.moves() != 0 {
            // They started from the cursor that this replaces.
            self.active = None;
            self.session.cancel_relative(CancelReason::SourceChanged);
        }
        self.place(editor, targets)
    }
    /// Carry out the waiting motions whose start and target rows are all on the
    /// page on screen; the others go to the worker. True if a cursor moved.
    pub fn answer_steps(&mut self, editor: &mut Editor) -> bool {
        let mut moved = false;
        while self.active.is_none()
            && self.session.relative.mutation_gate() == MutationGate::RefusedPending
            && let Some(RelativeRecord { input, .. }) = self.session.relative.head()
            && let RelativeKind::Move { motion, count, extend } = input.kind
            && let Some(targets) = self.targets_on_page(motion, count, extend)
            && self.place(editor, targets).is_ok()
        {
            self.session.relative.answered();
            moved = true;
        }
        moved
    }
    fn targets_on_page(&self, motion: VisualMotion, count: u32, extend: bool) -> Option<CursorSet> {
        let page = self.page()?;
        let state = self.current().ok()?;
        let mut targets = CursorSet::new(self.budget(), state.cursors.cursors(), state.cursors.primary).ok()?;
        for cursor in &mut targets.cursors.data {
            let head = SourcePoint { byte: cursor.head, affinity: cursor.head_affinity };
            let row = page.row_beside(page.row_of(head)?, motion, count)?;
            let goal = cursor.desired_cell.or(Some(page.source_to_screen(head.byte, head.affinity)?.cell))?;
            let target = page.hit_test(row, usize::from(goal))?;
            (cursor.head, cursor.head_affinity, cursor.desired_cell) = (target.byte, target.affinity, Some(goal));
            if !extend {
                (cursor.anchor, cursor.anchor_affinity) = (target.byte, target.affinity);
            }
        }
        targets.normalized(self.budget()).ok()
    }
    fn place(&mut self, editor: &mut Editor, targets: CursorSet) -> WrapResult<()> {
        let state = self.current()?;
        if !Self::editor_matches(state, editor) {
            return Err(WrapError::Stale);
        }
        // A click or a drag step inside one cell changes nothing.
        if state.cursors.primary == targets.primary && state.cursors.cursors() == targets.cursors() {
            return Ok(());
        }
        let generation = self.generation()?;
        editor.place_visual_cursors(&targets);
        self.set_cursors(targets, generation);
        Ok(())
    }
    /// Text may change unless a cursor motion has not been carried out yet.
    pub fn mutation_gate(&self) -> MutationGate {
        if self.terminal {
            return MutationGate::RefusedFailed;
        }
        if self.session.relative.moves() == 0 {
            return MutationGate::Allowed;
        }
        self.session.relative.mutation_gate()
    }
    /// The page of this text could not be laid out, and none is on its way.
    pub fn page_failed(&self) -> bool {
        self.terminal || self.page().is_none() && self.desired.is_none_or(|desired| desired.failed)
    }
    /// A motion or scroll step will move the page on screen.
    pub fn page_moving(&self) -> bool {
        !self.session.relative.is_empty()
    }
    /// The rows on screen belong to the text before an edit and stay until the
    /// next page arrives.
    pub fn keeps_rows(&self) -> bool {
        self.current().is_ok_and(|state| state.page.as_ref().is_some_and(|page| page.key != state.fence.key))
    }
    /// No page of this text can be built in this window, so its body has to be
    /// shown without word wrap. Steps that wait for the page are dropped. The
    /// next edit or another window size asks for a page again.
    pub fn page_refused(&mut self) -> bool {
        let refused = self.page_failed();
        if refused {
            self.active = None;
            self.session.cancel_relative(CancelReason::BodyChanged);
        }
        refused
    }
    /// Escape, or the end of a drag: drop the steps that have not happened. The
    /// page that is wanted still comes, and one that failed is tried again.
    pub fn cancel_steps(&mut self, reason: CancelReason) -> CancelledInputs {
        let moves = self.session.relative.moves();
        self.active = None;
        let cancelled = self.session.cancel_relative(reason);
        if let Some(desired) = self.desired.filter(|desired| desired.failed) {
            let _ = self.desire(desired.top, desired.reveal);
        }
        CancelledInputs { records: moves, ..cancelled }
    }
    pub fn cancel(&mut self, reason: CancelReason) -> CancelledInputs {
        self.active = None;
        self.desired = None;
        let mut cancelled = self.session.cancel(reason);
        if let Some(previous) = self.pending_cancelled.take() {
            cancelled.records += previous.records;
        }
        cancelled
    }
    pub fn retry_relative(&mut self) -> WrapResult<()> {
        if self.terminal {
            return Err(WrapError::Closed);
        }
        let id = self.session.relative.head().ok_or(WrapError::Invalid("no relative input to retry"))?.id;
        self.session.retry_relative(id)?;
        self.active = None;
        Ok(())
    }
    /// Exact refusal owns the original Arc or the entire constructed request.
    /// Busy leaves the accepted FIFO head intact. No source is stored here.
    pub fn drive(&mut self, source: Arc<dyn WrapSource>) -> ControlFlow<WrapHostSourceRefusal, ()> {
        let refuse = |source, error| {
            ControlFlow::Break(WrapHostSourceRefusal { owner: WrapHostSourceOwner::from_source(source), error })
        };
        let state = match self.current() {
            Ok(state) => state,
            Err(error) => return refuse(source, error),
        };
        if source.identity() != state.fence.key.source {
            return refuse(source, WrapError::Stale);
        }
        let relative = self.relative_ready();
        let (fence, anchor, intent, relative_id) = if relative {
            let key = state.fence.key;
            let cursor_generation = state.fence.cursor_set_generation;
            let anchor = self.page().expect("a step has its page").anchor;
            let generation = match self.generation() {
                Ok(generation) => generation,
                Err(error) => {
                    if let Some(head) = self.session.relative.head() {
                        let _ = self.session.relative.mark_failed(head.id);
                    }
                    return refuse(source, error);
                }
            };
            let record = match self.session.relative.begin(key) {
                Ok(Some(record)) => record,
                _ => return refuse(source, WrapError::Stale),
            };
            let intent = match record.input.kind {
                RelativeKind::Scroll(delta) => LayoutIntent::ScrollRows(delta),
                RelativeKind::Move { motion, count, extend } => {
                    let state = self.display.as_deref().expect("current display");
                    let cursors = match CursorSet::new(self.budget(), state.cursors.cursors(), state.cursors.primary) {
                        Ok(cursors) => cursors,
                        Err(error) => {
                            let _ = self.session.relative.mark_failed(record.id);
                            return refuse(source, error);
                        }
                    };
                    LayoutIntent::MoveCursors { cursors, motion, count, extend }
                }
            };
            (
                NavigationFence { key, cursor_set_generation: cursor_generation, intent_generation: generation },
                anchor,
                intent,
                Some(record.id),
            )
        } else if let Some(desired) = self.desired.filter(|desired| !desired.submitted && !desired.failed) {
            let intent = LayoutIntent::Show { top: desired.top, reveal: desired.reveal };
            (desired.fence, TopAnchor::default(), intent, None)
        } else {
            return refuse(source, WrapError::Busy);
        };
        match self.session.submit(WrapRequest { fence, source, anchor, intent }) {
            ControlFlow::Break(failure) => {
                if !matches!(failure.error, WrapError::Busy) {
                    self.mark_failed(relative_id);
                }
                ControlFlow::Break(WrapHostSourceRefusal {
                    owner: WrapHostSourceOwner::from_request(failure.request),
                    error: failure.error,
                })
            }
            ControlFlow::Continue(()) => {
                if let Some(id) = relative_id {
                    self.active = Some(ActiveRelative { id, fence });
                    self.display.as_deref_mut().expect("current display").fence = fence;
                } else if let Some(desired) = &mut self.desired {
                    desired.submitted = true;
                }
                ControlFlow::Continue(())
            }
        }
    }
    pub fn page(&self) -> Option<&LayoutPage> {
        let state = self.current().ok()?;
        state.page.as_ref().filter(|page| page.key == state.fence.key)
    }
    /// Borrow endpoint affinities/goals as published; no snapshot or allocation.
    pub fn visual_cursors(&self) -> Option<&[VisualCursor]> {
        Some(self.current().ok()?.cursors.cursors())
    }
    pub fn primary_index(&self) -> Option<usize> {
        Some(self.current().ok()?.cursors.primary)
    }
    pub fn hit_test(&self, row: usize, cell: usize) -> Option<SourcePoint> {
        self.page()?.hit_test(row, cell)
    }
    pub fn caret(&self, byte: u64, affinity: CaretAffinity) -> Option<VisualPoint> {
        self.page()?.source_to_screen(byte, affinity)
    }
    pub fn syntax_windows(&self) -> &[Range<u64>] {
        self.page().map_or(&[], LayoutPage::syntax_windows)
    }
    pub fn check_syntax_request(&self, range: Range<u64>, margin: usize) -> WrapResult<()> {
        self.page().ok_or(WrapError::Stale)?.check_syntax_request(range, margin)
    }
    pub fn selection_cells(&self, row: usize, range: Range<u64>) -> impl Iterator<Item = Range<u16>> + '_ {
        self.page().into_iter().flat_map(move |page| page.selection_cells(row, range.clone()))
    }

    /// Consume at most the single bounded ready slot, only against registered
    /// CURRENT lane fences. Never authorize a result using its own identity.
    pub fn drain(&mut self, editor: Option<&mut Editor>) -> ControlFlow<WrapHostDrainFailure, WrapHostUpdate> {
        self.drain_with_fault(editor, crate::editor::visual::PrepareFault::None)
    }
    fn drain_with_fault(
        &mut self,
        editor: Option<&mut Editor>,
        fault: crate::editor::visual::PrepareFault,
    ) -> ControlFlow<WrapHostDrainFailure, WrapHostUpdate> {
        if let Some(error) = self.session.terminal_failure() {
            self.terminal = true;
            self.availability = WrapHostAvailability::Failed;
            return ControlFlow::Continue(WrapHostUpdate { failure: Some(error), ..WrapHostUpdate::default() });
        }
        let live = self.current().is_ok()
            && editor
                .as_deref()
                .zip(self.display.as_deref())
                .is_some_and(|(editor, state)| Self::editor_matches(state, editor));
        if !live {
            // A borrowed-out editor/body never installs a late page or motion.
            self.session.take_registered_update(None, None);
            return ControlFlow::Continue(WrapHostUpdate::default());
        }
        let relative_fence = self.active.map(|active| active.fence);
        let desired_fence = self.desired.filter(|desired| desired.submitted).map(|desired| desired.fence);
        let progress = relative_fence
            .and_then(|fence| self.session.take_progress(fence))
            .or_else(|| desired_fence.and_then(|fence| self.session.take_progress(fence)));
        // The worker validates/retires stale ready ownership BEFORE reserving
        // both publication slots, under the SAME lock. Pre-reserving here can
        // strand a stale ready slot forever without another frontend wake.
        let (mut update, source_permit, publication_permit) =
            match self.session.take_registered_update_with_retirement(relative_fence, desired_fence) {
                Ok(Some(ready)) => ready,
                Ok(None) | Err(WrapError::Busy) => {
                    return ControlFlow::Continue(WrapHostUpdate { progress, ..WrapHostUpdate::default() });
                }
                Err(error) => return self.closed_failure(error),
            };
        let relative_id = update.relative_id;
        let request_fence = update.fence;
        let result = std::mem::replace(&mut update.result, Err(WrapError::Cancelled));
        let payload = match result {
            Ok(payload) => payload,
            Err(error) => {
                self.mark_failed(relative_id);
                return self.retire_update(
                    source_permit,
                    update,
                    WrapHostUpdate { progress, failure: Some(error), publication: None },
                );
            }
        };
        let state = self.display.as_deref_mut().expect("live display");
        let navigation = match payload {
            LayoutPayload::Navigation(navigation) => navigation,
            LayoutPayload::Page(page) => {
                let damage = WrapHostDamage::between(state.cursors.on(&page), state.on_screen());
                let mut page = Some(*page);
                if let Err(permit) = publication_permit.publish(|| {
                    let old = state.page.replace(page.take().expect("page owner"));
                    ((), old.map(RetiredOwner::Page))
                }) {
                    update.result = Ok(LayoutPayload::Page(Box::new(page.take().expect("unaccepted page"))));
                    self.terminal = true;
                    return ControlFlow::Break(WrapHostDrainFailure {
                        error: WrapError::Closed,
                        update: WrapHostUpdate::default(),
                        owner: Some(RetiredOwner::Update(update)),
                        permit: Some(permit),
                        prepared: None,
                    });
                }
                state.drawn = None;
                self.changed = None;
                self.top = PageTop::Anchor(state.page.as_ref().expect("published page").anchor);
                if let Err(error) = self.finish_publication(relative_id, request_fence) {
                    return self.retire_update(
                        source_permit,
                        update,
                        WrapHostUpdate { progress, failure: Some(error), publication: None },
                    );
                }
                return self.retire_update(
                    source_permit,
                    update,
                    WrapHostUpdate {
                        progress,
                        failure: None,
                        publication: Some(WrapHostPublication {
                            damage,
                            cursor_damage: None,
                            relative_id,
                            fence: request_fence,
                        }),
                    },
                );
            }
        };
        let previous_fence = state.fence;
        state.fence = request_fence;
        let editor = editor.expect("live editor");
        let prepared = match editor.prepare_visual_cursor_commit_with_fault(
            state,
            *navigation,
            request_fence,
            self.session.budget(),
            publication_permit,
            fault,
        ) {
            ControlFlow::Continue(prepared) => prepared,
            ControlFlow::Break(failure) => {
                state.fence = previous_fence;
                update.result = Ok(LayoutPayload::Navigation(Box::new(failure.navigation)));
                drop(failure.permit);
                self.mark_failed(relative_id);
                return self.retire_update(
                    source_permit,
                    update,
                    WrapHostUpdate { progress, failure: Some(failure.error), publication: None },
                );
            }
        };
        match editor.commit_visual_cursor_update(state, prepared, request_fence) {
            ControlFlow::Continue(published) => {
                let page = state.page.as_ref().expect("published navigation page");
                let damage = WrapHostDamage::of(published.damage.damage(), usize::from(page.key.geometry.rows));
                self.changed = None;
                self.top = PageTop::Anchor(page.anchor);
                if let Err(error) = self.finish_publication(relative_id, request_fence) {
                    return self.retire_update(
                        source_permit,
                        update,
                        WrapHostUpdate { progress, failure: Some(error), publication: None },
                    );
                }
                // Any old desired fill was resolved against the previous
                // cursor set. It cannot install after this publication.
                self.desired = None;
                self.retire_update(
                    source_permit,
                    update,
                    WrapHostUpdate {
                        progress,
                        failure: None,
                        publication: Some(WrapHostPublication {
                            damage,
                            cursor_damage: Some(published.damage),
                            relative_id,
                            fence: published.fence,
                        }),
                    },
                )
            }
            ControlFlow::Break(failure) => {
                state.fence = previous_fence;
                self.mark_failed(relative_id);
                match failure.prepared.retire() {
                    ControlFlow::Continue(()) => self.retire_update(
                        source_permit,
                        update,
                        WrapHostUpdate { progress, failure: Some(failure.error), publication: None },
                    ),
                    ControlFlow::Break(prepared) => {
                        self.terminal = true;
                        ControlFlow::Break(WrapHostDrainFailure {
                            error: failure.error,
                            owner: Some(RetiredOwner::Update(update)),
                            update: WrapHostUpdate::default(),
                            permit: Some(source_permit),
                            prepared: Some(prepared),
                        })
                    }
                }
            }
        }
    }
    fn mark_failed(&mut self, relative_id: Option<u64>) {
        if let Some(id) = relative_id {
            let _ = self.session.relative.mark_failed(id);
        } else if let Some(desired) = &mut self.desired {
            desired.failed = true;
            // The waiting steps need that page.
            if self.page().is_none()
                && let Some(head) = self.session.relative.head()
            {
                let _ = self.session.relative.mark_failed(head.id);
            }
        }
    }
    fn finish_publication(&mut self, relative_id: Option<u64>, fence: NavigationFence) -> WrapResult<()> {
        if let Some(id) = relative_id {
            if self.active.is_none_or(|active| active.id != id || active.fence != fence) {
                self.terminal = true;
                return Err(WrapError::Stale);
            }
            if self.session.published_relative(id, fence).is_err() {
                self.terminal = true;
                return Err(WrapError::Stale);
            }
            self.active = None;
        } else {
            self.desired = None;
        }
        Ok(())
    }
    fn closed_failure(&mut self, error: WrapError) -> ControlFlow<WrapHostDrainFailure, WrapHostUpdate> {
        self.terminal = true;
        ControlFlow::Break(WrapHostDrainFailure {
            error,
            update: WrapHostUpdate::default(),
            owner: None,
            permit: None,
            prepared: None,
        })
    }
    fn retire_update(
        &mut self,
        permit: RetirementPermit,
        update: LayoutUpdate,
        value: WrapHostUpdate,
    ) -> ControlFlow<WrapHostDrainFailure, WrapHostUpdate> {
        let mut owner = Some(RetiredOwner::Update(update));
        match permit.publish(|| ((), owner.take())) {
            Ok(()) => ControlFlow::Continue(value),
            Err(permit) => {
                self.terminal = true;
                ControlFlow::Break(WrapHostDrainFailure {
                    error: WrapError::Closed,
                    update: value,
                    owner,
                    permit: Some(permit),
                    prepared: None,
                })
            }
        }
    }
    #[must_use = "settle off UI before document cleanup; retain failure ticket for retry"]
    pub fn stop(self) -> WrapHostSettlementTicket {
        WrapHostSettlementTicket { worker: self.session.stop(), display: self.display, _charge: self._charge }
    }
}

#[must_use = "dropping or detaching is not settlement"]
pub struct WrapHostSettlementTicket {
    worker: SettlementTicket,
    display: Option<Box<VisualEditorState>>,
    _charge: AllocationCharge,
}
pub struct WrapHostSettlementFailure {
    pub ticket: WrapHostSettlementTicket,
    pub error: WrapError,
}
impl fmt::Debug for WrapHostSettlementFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WrapHostSettlementFailure").field("error", &self.error).finish_non_exhaustive()
    }
}
impl WrapHostSettlementTicket {
    /// OFF UI. Failure preserves the exact worker and display owners together.
    pub fn settle(self, timeout: Duration) -> Result<(), WrapHostSettlementFailure> {
        let Self { worker, display, _charge } = self;
        match worker.settle(timeout) {
            Ok(()) => {
                drop(display);
                Ok(())
            }
            Err(failure) => Err(WrapHostSettlementFailure {
                error: failure.error,
                ticket: Self { worker: failure.ticket, display, _charge },
            }),
        }
    }
    pub fn retained_bytes(&self) -> usize {
        self.worker.retained_bytes()
    }
}

#[cfg(test)]
#[path = "wrap_host_tests.rs"]
mod tests;
