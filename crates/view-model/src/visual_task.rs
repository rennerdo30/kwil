//! Worker-only continuations for the shared visual-row engine.
//!
//! API candidate for ROOT. This module is deliberately not registered in lib.rs.
//! ROOT's registration is a child of visual_rows (it uses that engine's private
//! admitted row/page/checkpoint types): #[path = "visual_task.rs"] mod task;
//! Source/index adapters must implement the cooperative contract below; an OS
//! WouldBlock is an error, never a scheduling signal. No synchronous fallback
//! is supplied. Query state is owned by the invocation, not a source-global
//! mutable slot. Associated query types are statically sized and must include
//! every retained cursor/decoder/record, rather than an extensible byte buffer.
//!
//! Charges share AllocationBudget with the engine, pages and source admission.
//! Constructor admission covers by-value construction/return overlap. Source
//! windows and source-read staging use fallible admitted heap storage; only
//! bounded display/scalar scratch and query headers are inline. An
//! adapter with additional resident storage must reserve it in that same
//! aggregate before construction and retain that reservation with its query.
use crate::grid::{GraphemeStep, GraphemeStepper};
use crate::visual_rows::{
    AllocationBudget, DISPLAY_BYTES, MetadataReservation, SOURCE_WINDOW, SourceIdentity, WrapError,
};
use kwil_core_text::compare_input::{InputError, LineSpan, Rank, ReadWork, Step, Terminator};
use std::{
    marker::PhantomData,
    mem::size_of,
    ops::{ControlFlow, Range},
    rc::Rc,
    sync::atomic::AtomicBool,
};

#[derive(Debug)]
pub enum TaskError {
    Layout(WrapError),
    Source(InputError),
}
impl From<WrapError> for TaskError {
    fn from(error: WrapError) -> Self {
        Self::Layout(error)
    }
}
impl From<InputError> for TaskError {
    fn from(error: InputError) -> Self {
        Self::Source(error)
    }
}
#[must_use]
pub enum TaskPoll<T> {
    Pending,
    Ready(T),
    Cancelled,
    Failed(TaskError),
}
impl<T> From<Step<T>> for TaskPoll<T> {
    fn from(step: Step<T>) -> Self {
        match step {
            Step::Pending => Self::Pending,
            Step::Ready(value) => Self::Ready(value),
            Step::Cancelled => Self::Cancelled,
            Step::Failed(error) => Self::Failed(error.into()),
        }
    }
}
macro_rules! ready {
    ($step:expr) => {
        match $step {
            TaskPoll::Ready(value) => value,
            TaskPoll::Pending => return TaskPoll::Pending,
            TaskPoll::Cancelled => return TaskPoll::Cancelled,
            TaskPoll::Failed(error) => return TaskPoll::Failed(error),
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceMetadata {
    pub identity: SourceIdentity,
    pub len: u64,
    pub line_count: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// Exact containing logical source atom. Opaque atoms are never split.
    pub source: Range<u64>,
    pub opaque: bool,
}

/// All functions run on the EXISTING worker. metadata/new_* do no source I/O
/// or traversal. new_read_query may allocate only through its explicit shared
/// budget argument and returns admission refusal before any source access.
/// Queries own admitted resumable source/index state.
/// They are never reset after Pending. Every source, index, provenance, decoder,
/// replay and copy visit is charged BEFORE access, including repeated reads.
/// Other new_* constructors remain allocation-free. No adapter may silently
/// allocate in any query constructor or create an independent allowance.
///
/// poll_read leaves output untouched on Pending, cancellation AND error. A
/// ReadLease adapter must stage its OS read before publishing; ReadLease's raw
/// read_at only promises this for Pending/cancellation. Ready returns a nonzero
/// short prefix unless at EOF. LineSpan carries the complete CR, LF or CRLF
/// terminator. An ordinary byte source must explicitly
/// return nonopaque provenance, never infer it from a display marker's bytes.
pub trait CooperativeSource {
    type LineQuery;
    type RankQuery;
    type ReadQuery;
    type ProvenanceQuery;
    fn metadata(&self) -> SourceMetadata;
    fn new_line_query(&self, line: u64) -> Self::LineQuery;
    fn new_rank_query(&self, byte: u64) -> Self::RankQuery;
    fn new_read_query(&self, at: u64, length: usize, budget: &AllocationBudget) -> Result<Self::ReadQuery, WrapError>;
    fn new_provenance_query(&self, byte: u64) -> Self::ProvenanceQuery;
    fn poll_line(&self, query: &mut Self::LineQuery, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<LineSpan>;
    fn poll_rank(&self, query: &mut Self::RankQuery, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<Rank>;
    fn poll_read(
        &self,
        query: &mut Self::ReadQuery,
        output: &mut [u8],
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<usize>;
    fn poll_provenance(
        &self,
        query: &mut Self::ProvenanceQuery,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<Provenance>;
}

/// One exact bounded access envelope; credit cannot fund a different access.
/// Accumulation permits a 4-byte scalar or fixed record with one-byte quanta.
/// Cancellation destroys its prepaid credit and never performs the access.
#[derive(Default)]
pub struct WorkCredit {
    required: Option<ReadWork>,
    paid: ReadWork,
}
impl WorkCredit {
    pub fn poll(&mut self, required: ReadWork, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<ReadWork> {
        if self.required.is_some_and(|old| old != required) {
            return TaskPoll::Failed(WrapError::Invalid("changed prepaid access").into());
        }
        self.required = Some(required);
        let bytes = work.bytes.min(required.bytes - self.paid.bytes);
        let operations = work.operations.min(required.operations - self.paid.operations);
        match work.debit(bytes, operations, cancel) {
            Step::Ready(()) => {}
            Step::Cancelled => {
                *self = Self::default();
                return TaskPoll::Cancelled;
            }
            Step::Pending => return TaskPoll::Pending,
            Step::Failed(error) => return TaskPoll::Failed(error.into()),
        }
        self.paid.bytes += bytes;
        self.paid.operations += operations;
        if self.paid == required {
            *self = Self::default();
            TaskPoll::Ready(required)
        } else {
            TaskPoll::Pending
        }
    }
}

struct WindowRead<Q> {
    at: u64,
    wanted: usize,
    query: Q,
    returned: Option<usize>,
    copied: usize,
}

/// One exact, fallibly allocated worker scratch window. Capacity is admitted
/// before the allocator is called, inspected afterward, and held in the same
/// AllocationBudget through every pending/error owner. resize initializes the
/// HEAP allocation; no [u8; SOURCE_WINDOW] value is constructed on the stack.
pub struct TaskBytes {
    storage: crate::visual_rows::AccountedVec<u8>,
}
impl TaskBytes {
    pub fn try_new(budget: &AllocationBudget, length: usize) -> Result<Self, WrapError> {
        if length > SOURCE_WINDOW {
            return Err(WrapError::Admission("scratch window bound"));
        }
        let mut storage = crate::visual_rows::AccountedVec::new(budget, length, length)?;
        storage.reserve_len(length)?;
        storage.data.resize(length, 0);
        Ok(Self { storage })
    }
    pub fn capacity(&self) -> usize {
        self.storage.data.capacity()
    }
}
impl std::ops::Deref for TaskBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.storage.data
    }
}
impl std::ops::DerefMut for TaskBytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.storage.data
    }
}

/// Source adapters can reject an accidentally different aggregate before
/// allocating scratch. Pointer equality is used only for budget ownership,
/// never as document/source identity or content equality.
pub(crate) fn same_budget(left: &AllocationBudget, right: &AllocationBudget) -> bool {
    std::sync::Arc::ptr_eq(&left.0, &right.0)
}

#[cfg(test)]
thread_local! {
    /// Bytes that were looked at in advance on this thread, for tests of the work a row takes.
    pub(crate) static LOOKED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Retains BOTH windows through a pause. Staging isolates source OS failures;
/// cache publication occurs only after its admitted copy has completed.
pub struct ReaderContinuation<S: CooperativeSource> {
    bytes: TaskBytes,
    staging: TaskBytes,
    budget: AllocationBudget,
    start: u64,
    length: usize,
    chunk_limit: usize,
    window: Option<WindowRead<S::ReadQuery>>,
    line_query: Option<(u64, S::LineQuery)>,
    line_cache: Option<(u64, LineSpan)>,
    provenance_query: Option<(u64, S::ProvenanceQuery)>,
    provenance_cache: Option<Provenance>,
    read_bytes: u64,
}
impl<S: CooperativeSource> ReaderContinuation<S> {
    fn try_new(budget: &AllocationBudget, chunk_limit: usize) -> Result<Self, WrapError> {
        Ok(Self {
            bytes: TaskBytes::try_new(budget, SOURCE_WINDOW)?,
            staging: TaskBytes::try_new(budget, SOURCE_WINDOW)?,
            budget: budget.clone(),
            start: 0,
            length: 0,
            chunk_limit,
            window: None,
            line_query: None,
            line_cache: None,
            provenance_query: None,
            provenance_cache: None,
            read_bytes: 0,
        })
    }
    pub fn read_bytes(&self) -> u64 {
        self.read_bytes
    }
    /// Bytes from `at` on that are already here.
    fn ready_bytes(&self, at: u64, end: u64) -> &[u8] {
        let ready = self.start..self.start + self.length as u64;
        if self.window.is_some() || !ready.contains(&at) {
            return &[];
        }
        &self.bytes[(at - self.start) as usize..(end.min(ready.end) - self.start) as usize]
    }
    /// The same as text, as far as it is known to be readable.
    fn ready_text(&self, at: u64, end: u64) -> &str {
        let Some(span) = self.provenance_cache.as_ref().filter(|span| !span.opaque && span.source.contains(&at)) else {
            return "";
        };
        let bytes = self.ready_bytes(at, end.min(span.source.end));
        #[cfg(test)]
        LOOKED_AT.set(LOOKED_AT.get() + bytes.len());
        let valid = std::str::from_utf8(bytes).map_or_else(|error| error.valid_up_to(), str::len);
        std::str::from_utf8(&bytes[..valid]).expect("checked text")
    }
    /// The line after `span`, if its end is already here. The rules for a line
    /// break are the ones of the line index.
    fn next_line(&self, span: LineSpan, metadata: SourceMetadata, last: bool) -> Option<LineSpan> {
        let (start, len) = (span.end, metadata.len);
        if span.terminator == Terminator::None {
            return None;
        }
        if last {
            return Some(LineSpan { start, content_end: len, end: len, terminator: Terminator::None });
        }
        let bytes = self.ready_bytes(start, len);
        let at = memchr::memchr2(b'\n', b'\r', bytes)?;
        let content_end = start + at as u64;
        let (terminator, breaks) = match (bytes[at], bytes.get(at + 1)) {
            (b'\n', _) => (Terminator::Lf, 1),
            (_, Some(b'\n')) => (Terminator::CrLf, 2),
            (_, Some(_)) => (Terminator::Cr, 1),
            (_, None) => return None,
        };
        Some(LineSpan { start, content_end, end: content_end + breaks, terminator })
    }
    fn check(work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<()> {
        work.debit(0, 0, cancel).into()
    }
    pub fn byte(&mut self, source: &S, at: u64, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<Option<u8>> {
        ready!(Self::check(work, cancel));
        let metadata = source.metadata();
        if at >= metadata.len {
            return TaskPoll::Ready(None);
        }
        if self.window.is_none() && (at < self.start || at - self.start >= self.length as u64) {
            let wanted = self.chunk_limit.min((metadata.len - at).min(SOURCE_WINDOW as u64) as usize);
            let query = match source.new_read_query(at, wanted, &self.budget) {
                Ok(query) => query,
                Err(error) => return TaskPoll::Failed(error.into()),
            };
            self.window = Some(WindowRead { at, wanted, query, returned: None, copied: 0 });
        }
        if let Some(window) = &mut self.window {
            if window.at != at {
                return TaskPoll::Failed(WrapError::Invalid("changed pending byte query").into());
            }
            if window.returned.is_none() {
                let count =
                    ready!(source.poll_read(&mut window.query, &mut self.staging[..window.wanted], work, cancel));
                if count == 0 || count > window.wanted {
                    return TaskPoll::Failed(WrapError::Invalid("short/invalid source window").into());
                }
                self.read_bytes = match self.read_bytes.checked_add(count as u64) {
                    Some(value) => value,
                    None => return TaskPoll::Failed(WrapError::Admission("source read progress overflow").into()),
                };
                window.returned = Some(count);
                self.length = 0;
            }
            let count = window.returned.expect("completed read");
            while window.copied < count {
                let n = (count - window.copied).min(work.bytes.min(SOURCE_WINDOW as u64) as usize);
                if n == 0 || work.operations == 0 {
                    return TaskPoll::Pending;
                }
                ready!(TaskPoll::from(work.debit(n as u64, 1, cancel)));
                let end = window.copied + n;
                self.bytes[window.copied..end].copy_from_slice(&self.staging[window.copied..end]);
                window.copied = end;
            }
            self.start = window.at;
            self.length = count;
            self.window = None;
        }
        ready!(TaskPoll::from(work.debit(1, 1, cancel)));
        TaskPoll::Ready(Some(self.bytes[(at - self.start) as usize]))
    }
    pub fn line(&mut self, source: &S, line: u64, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<LineSpan> {
        ready!(Self::check(work, cancel));
        if let Some((old, span)) = self.line_cache
            && old == line
        {
            return TaskPoll::Ready(span);
        }
        // Rows go down line by line, and the text of the next one is mostly here.
        // The index would count line breaks from its last checkpoint instead.
        let metadata = source.metadata();
        if self.line_query.is_none()
            && let Some((_, span)) = self.line_cache.filter(|(old, _)| old + 1 == line)
            && let Some(next) = self.next_line(span, metadata, line + 1 == metadata.line_count)
            && next.end - next.start < work.bytes
            && work.operations > 0
        {
            ready!(TaskPoll::from(work.debit(next.end - next.start, 1, cancel)));
            self.line_cache = Some((line, next));
            return TaskPoll::Ready(next);
        }
        if self.line_query.is_none() {
            self.line_query = Some((line, source.new_line_query(line)));
        }
        let (old, query) = self.line_query.as_mut().expect("line query");
        if *old != line {
            return TaskPoll::Failed(WrapError::Invalid("changed pending line query").into());
        }
        let span = ready!(source.poll_line(query, work, cancel));
        let terminator = match span.terminator {
            Terminator::None => 0,
            Terminator::Lf | Terminator::Cr => 1,
            Terminator::CrLf => 2,
        };
        if span.start > span.content_end
            || span.content_end > span.end
            || span.end > source.metadata().len
            || span.end - span.content_end != terminator
        {
            return TaskPoll::Failed(WrapError::Invalid("invalid complete line metadata").into());
        }
        self.line_cache = Some((line, span));
        self.line_query = None;
        TaskPoll::Ready(span)
    }
    pub fn provenance(
        &mut self,
        source: &S,
        at: u64,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<Provenance> {
        ready!(Self::check(work, cancel));
        if let Some(span) = &self.provenance_cache
            && span.source.contains(&at)
        {
            return TaskPoll::Ready(span.clone());
        }
        if self.provenance_query.is_none() {
            self.provenance_query = Some((at, source.new_provenance_query(at)));
        }
        let (old, query) = self.provenance_query.as_mut().expect("provenance query");
        if *old != at {
            return TaskPoll::Failed(WrapError::Invalid("changed pending provenance query").into());
        }
        let span = ready!(source.poll_provenance(query, work, cancel));
        if !span.source.contains(&at) || span.source.end > source.metadata().len {
            return TaskPoll::Failed(WrapError::Invalid("invalid source provenance span").into());
        }
        self.provenance_cache = Some(span.clone());
        self.provenance_query = None;
        TaskPoll::Ready(span)
    }
}

#[derive(Clone, Copy)]
pub struct Scalar {
    bytes: [u8; 4],
    pub length: usize,
    pub valid: bool,
}
impl Scalar {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.length]).expect("validated scalar")
    }
}
pub struct ScalarRead {
    at: u64,
    end: u64,
    bytes: [u8; 4],
    loaded: usize,
    wanted: usize,
    credit: WorkCredit,
}
impl ScalarRead {
    fn new(at: u64, end: u64) -> Self {
        Self { at, end, bytes: [0; 4], loaded: 0, wanted: 1, credit: WorkCredit::default() }
    }
    fn poll<S: CooperativeSource>(
        &mut self,
        reader: &mut ReaderContinuation<S>,
        source: &S,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<Scalar> {
        if self.loaded == 0 {
            self.bytes[0] = match ready!(reader.byte(source, self.at, work, cancel)) {
                Some(value) => value,
                None => return TaskPoll::Failed(WrapError::Invalid("missing scalar").into()),
            };
            self.loaded = 1;
            self.wanted = match self.bytes[0] {
                0..=0x7f => 1,
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 0,
            };
            if self.wanted == 0 || self.at.saturating_add(self.wanted as u64) > self.end {
                return TaskPoll::Ready(Scalar { bytes: self.bytes, length: 1, valid: false });
            }
        }
        while self.loaded < self.wanted {
            let provenance = ready!(reader.provenance(source, self.at + self.loaded as u64, work, cancel));
            if provenance.opaque {
                return TaskPoll::Ready(Scalar { bytes: self.bytes, length: 1, valid: false });
            }
            self.bytes[self.loaded] = match ready!(reader.byte(source, self.at + self.loaded as u64, work, cancel)) {
                Some(value) => value,
                None => return TaskPoll::Failed(WrapError::Invalid("truncated scalar").into()),
            };
            self.loaded += 1;
        }
        ready!(self.credit.poll(ReadWork::new(self.wanted as u64, 1), work, cancel));
        let valid = std::str::from_utf8(&self.bytes[..self.wanted]).is_ok();
        TaskPoll::Ready(Scalar { bytes: self.bytes, length: if valid { self.wanted } else { 1 }, valid })
    }
}

struct PreviousScalar {
    end: u64,
    start: u64,
    length: u64,
    scalar: Option<ScalarRead>,
}
impl PreviousScalar {
    fn new(end: u64, start: u64) -> Self {
        Self { end, start, length: 1, scalar: None }
    }
    fn poll<S: CooperativeSource>(
        &mut self,
        reader: &mut ReaderContinuation<S>,
        source: &S,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<(u64, Scalar)> {
        while self.length <= 4 && self.end >= self.start.saturating_add(self.length) {
            let at = self.end - self.length;
            let query = self.scalar.get_or_insert_with(|| ScalarRead::new(at, self.end));
            let scalar = ready!(query.poll(reader, source, work, cancel));
            if scalar.valid && scalar.length as u64 == self.length {
                return TaskPoll::Ready((at, scalar));
            }
            self.length += 1;
            self.scalar = None;
        }
        TaskPoll::Failed(WrapError::Invalid("invalid grapheme pre-context").into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub source: Range<u64>,
    pub valid: bool,
    pub opaque: bool,
}
enum ClusterPhase {
    Start,
    Provenance,
    Scalar,
    Step,
    Context(u64),
    Provide(u64, Scalar),
}

/// The grapheme cursor, scalar in flight, backward context query and exact scan
/// offset ALL survive Pending. There is no cluster-sized buffer or restart.
pub struct GraphemeContinuation {
    next: u64,
    end: u64,
    context_start: u64,
    stepper: GraphemeStepper,
    start: u64,
    at: u64,
    scalar_query: Option<ScalarRead>,
    scalar: Option<Scalar>,
    previous: Option<PreviousScalar>,
    phase: ClusterPhase,
    credit: WorkCredit,
}
impl GraphemeContinuation {
    pub fn new(start: u64, end: u64) -> Result<Self, WrapError> {
        Ok(Self {
            next: start,
            end,
            context_start: start,
            stepper: GraphemeStepper::new(start, end).map_err(WrapError::Invalid)?,
            start,
            at: start,
            scalar_query: None,
            scalar: None,
            previous: None,
            phase: ClusterPhase::Start,
            credit: WorkCredit::default(),
        })
    }
    /// Text from here on that is already read, about as much as this many cells
    /// need, and whether the line ends with it.
    fn ready_text<'a, S: CooperativeSource>(
        &self,
        reader: &'a ReaderContinuation<S>,
        columns: usize,
    ) -> (&'a str, bool) {
        if !matches!(self.phase, ClusterPhase::Start) {
            return ("", false);
        }
        // A cell has one character of up to four bytes, or a few with marks. If
        // that is not enough for the row, the next part follows.
        let near = self.end.min(self.next.saturating_add(4 * columns as u64 + DISPLAY_BYTES as u64 / 4));
        let text = reader.ready_text(self.next, near);
        (text, self.next + text.len() as u64 == self.end)
    }
    /// The text up to here is done; a cluster starts here.
    fn skip_to(&mut self, at: u64) -> Result<(), WrapError> {
        self.next = at;
        self.reset(at)
    }
    fn finish(&mut self, end: u64, valid: bool, opaque: bool) -> TaskPoll<Option<Cluster>> {
        self.next = end;
        self.phase = ClusterPhase::Start;
        self.scalar_query = None;
        self.scalar = None;
        self.previous = None;
        TaskPoll::Ready(Some(Cluster { source: self.start..end, valid, opaque }))
    }
    fn reset(&mut self, at: u64) -> Result<(), WrapError> {
        self.stepper = GraphemeStepper::new(at, self.end).map_err(WrapError::Invalid)?;
        self.context_start = at;
        Ok(())
    }
    pub fn poll<S: CooperativeSource>(
        &mut self,
        reader: &mut ReaderContinuation<S>,
        source: &S,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<Option<Cluster>> {
        loop {
            ready!(ReaderContinuation::<S>::check(work, cancel));
            match self.phase {
                ClusterPhase::Start => {
                    if self.next >= self.end {
                        return TaskPoll::Ready(None);
                    }
                    self.start = self.next;
                    self.at = self.next;
                    self.phase = ClusterPhase::Provenance;
                }
                ClusterPhase::Provenance => {
                    let provenance = ready!(reader.provenance(source, self.at, work, cancel));
                    if provenance.opaque {
                        if self.at != self.start {
                            if let Err(error) = self.reset(self.at) {
                                return TaskPoll::Failed(error.into());
                            }
                            return self.finish(self.at, true, false);
                        }
                        if provenance.source.start != self.at || provenance.source.end > self.end {
                            return TaskPoll::Failed(WrapError::Invalid("opaque source endpoint is not exact").into());
                        }
                        if let Err(error) = self.reset(provenance.source.end) {
                            return TaskPoll::Failed(error.into());
                        }
                        return self.finish(provenance.source.end, false, true);
                    }
                    // The scalar may span multiple provenance pieces. Once
                    // its lead has been classified, do not replay that query
                    // while ScalarRead is paused on a continuation byte: that
                    // would evict the tail's provenance and spend each tiny
                    // quantum resolving the same two pieces forever.
                    self.phase = ClusterPhase::Scalar;
                }
                ClusterPhase::Scalar => {
                    let query = self.scalar_query.get_or_insert_with(|| ScalarRead::new(self.at, self.end));
                    let scalar = ready!(query.poll(reader, source, work, cancel));
                    self.scalar_query = None;
                    if !scalar.valid {
                        let end = if self.at == self.start { self.at + 1 } else { self.at };
                        if let Err(error) = self.reset(end) {
                            return TaskPoll::Failed(error.into());
                        }
                        return self.finish(end, self.at != self.start, false);
                    }
                    self.scalar = Some(scalar);
                    self.phase = ClusterPhase::Step;
                }
                ClusterPhase::Step => {
                    let scalar = self.scalar.expect("retained scalar");
                    ready!(self.credit.poll(ReadWork::new(scalar.length as u64, 1), work, cancel));
                    match self.stepper.step(self.at, scalar.text()) {
                        Ok(GraphemeStep::Boundary(end)) => return self.finish(end, true, false),
                        Ok(GraphemeStep::End) => return self.finish(self.end, true, false),
                        Ok(GraphemeStep::Scalar(next)) => {
                            self.at = next;
                            self.scalar = None;
                            self.phase = ClusterPhase::Provenance;
                        }
                        Ok(GraphemeStep::Context(end)) => self.phase = ClusterPhase::Context(end),
                        Err(message) => return TaskPoll::Failed(WrapError::Invalid(message).into()),
                    }
                }
                ClusterPhase::Context(end) => {
                    let query = self.previous.get_or_insert_with(|| PreviousScalar::new(end, self.context_start));
                    let (at, scalar) = ready!(query.poll(reader, source, work, cancel));
                    self.previous = None;
                    self.phase = ClusterPhase::Provide(at, scalar);
                }
                ClusterPhase::Provide(at, scalar) => {
                    ready!(self.credit.poll(ReadWork::new(scalar.length as u64, 1), work, cancel));
                    if let Err(message) = self.stepper.provide_context(at, scalar.text()) {
                        return TaskPoll::Failed(WrapError::Invalid(message).into());
                    }
                    self.phase = ClusterPhase::Step;
                }
            }
        }
    }
}

/// Constructor refusal transfers the exact source owner back. No Arc clone,
/// unsafe Send, hidden thread or final-drop source settlement is introduced.
#[must_use]
pub struct Refused<S> {
    pub source: S,
    pub error: WrapError,
}

/// Source-independent worker state. The higher-level shared engine owns this
/// value, so every yield retains the source, pending reader and provenance query
/// together. Drop/into_source MUST run on that existing owning worker.
#[must_use]
pub struct TaskContext<S: CooperativeSource> {
    pub source: S,
    pub reader: ReaderContinuation<S>,
    metadata: SourceMetadata,
    _header: MetadataReservation,
    _worker: PhantomData<Rc<()>>,
}
impl<S: CooperativeSource> TaskContext<S> {
    pub fn try_new(source: S, budget: &AllocationBudget, chunk_limit: usize) -> Result<Self, Refused<S>> {
        let metadata = source.metadata();
        if !(1..=SOURCE_WINDOW).contains(&chunk_limit) || metadata.line_count == 0 {
            return Err(Refused { source, error: WrapError::Invalid("invalid continuation metadata/chunk") });
        }
        let Some(bytes) = size_of::<Self>()
            .checked_mul(3)
            .and_then(|n| n.checked_add(3 * size_of::<GraphemeContinuation>() + DISPLAY_BYTES))
        else {
            return Err(Refused { source, error: WrapError::Admission("continuation header overflow") });
        };
        let header = match budget.reserve_metadata(bytes) {
            Ok(header) => header,
            Err(error) => return Err(Refused { source, error }),
        };
        let reader = match ReaderContinuation::try_new(budget, chunk_limit) {
            Ok(reader) => reader,
            Err(error) => return Err(Refused { source, error }),
        };
        Ok(Self { source, reader, metadata, _header: header, _worker: PhantomData })
    }
    pub fn check(&self, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<()> {
        ready!(ReaderContinuation::<S>::check(work, cancel));
        if self.source.metadata() != self.metadata {
            return TaskPoll::Failed(WrapError::Stale.into());
        }
        TaskPoll::Ready(())
    }
    pub fn into_source(self) -> S {
        self.source
    }
}

/// ReadLease has an all-or-error OS read, followed by a separately prepaid
/// publication. Holding the returned prefix in the query guarantees output is
/// unchanged even when the next quantum cannot fund the caller transfer.
pub struct LeaseReadQuery {
    read_owner: u64,
    at: u64,
    length: usize,
    bytes: TaskBytes,
    returned: Option<usize>,
    io_credit: WorkCredit,
    copy_credit: WorkCredit,
    _metadata: MetadataReservation,
}
impl<A: kwil_core_text::compare_input::Admission> CooperativeSource for crate::compare_source::CompareSource<A> {
    type LineQuery = kwil_core_text::compare_input::LineLookup;
    type RankQuery = kwil_core_text::compare_input::RankLookup;
    type ReadQuery = LeaseReadQuery;
    type ProvenanceQuery = kwil_core_text::compare_input::AtomLookup;
    fn metadata(&self) -> SourceMetadata {
        SourceMetadata {
            identity: self.identity(),
            len: self.lease().byte_len(),
            line_count: self.lease().line_count(),
        }
    }
    fn new_line_query(&self, line: u64) -> Self::LineQuery {
        Self::LineQuery::new(line)
    }
    fn new_rank_query(&self, byte: u64) -> Self::RankQuery {
        Self::RankQuery::new(byte)
    }
    fn new_read_query(&self, at: u64, length: usize, budget: &AllocationBudget) -> Result<Self::ReadQuery, WrapError> {
        let metadata = budget.reserve_metadata(3 * size_of::<LeaseReadQuery>())?;
        Ok(LeaseReadQuery {
            read_owner: self.read_owner_id(),
            at,
            length,
            bytes: TaskBytes::try_new(budget, length)?,
            returned: None,
            io_credit: WorkCredit::default(),
            copy_credit: WorkCredit::default(),
            _metadata: metadata,
        })
    }
    fn new_provenance_query(&self, byte: u64) -> Self::ProvenanceQuery {
        Self::ProvenanceQuery::new(byte)
    }
    fn poll_line(&self, query: &mut Self::LineQuery, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<LineSpan> {
        self.lease().line_span(query, work, cancel).into()
    }
    fn poll_rank(&self, query: &mut Self::RankQuery, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<Rank> {
        self.lease().rank(query, work, cancel).into()
    }
    fn poll_read(
        &self,
        query: &mut Self::ReadQuery,
        output: &mut [u8],
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<usize> {
        ready!(TaskPoll::from(work.debit(0, 0, cancel)));
        // CompareSource clones share this private Shared owner's nonce. A
        // separately acquired source with equal InputIdentity must never use
        // this query, including when its OS read already staged a prefix.
        // No source clone, pointer-derived key or additional slot is needed.
        if query.read_owner != self.read_owner_id() {
            return TaskPoll::Failed(InputError::QueryChanged.into());
        }
        if output.len() != query.length || query.length > SOURCE_WINDOW {
            return TaskPoll::Failed(WrapError::Invalid("changed lease read query").into());
        }
        if query.returned.is_none() {
            let required = ReadWork::new(query.length as u64 * 2, 1);
            let mut paid = ready!(query.io_credit.poll(required, work, cancel));
            let count = match self.lease().read_at(
                kwil_core_text::compare_input::PayloadSpace::Logical,
                query.at,
                &mut query.bytes[..query.length],
                &mut paid,
                cancel,
            ) {
                Step::Ready(count) => count,
                Step::Pending => {
                    return TaskPoll::Failed(WrapError::Invalid("lease exceeded prepaid read envelope").into());
                }
                Step::Cancelled => return TaskPoll::Cancelled,
                Step::Failed(error) => return TaskPoll::Failed(error.into()),
            };
            query.returned = Some(count);
        }
        let count = query.returned.expect("retained lease read");
        ready!(query.copy_credit.poll(ReadWork::new(count as u64, 1), work, cancel));
        output[..count].copy_from_slice(&query.bytes[..count]);
        TaskPoll::Ready(count)
    }
    fn poll_provenance(
        &self,
        query: &mut Self::ProvenanceQuery,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<Provenance> {
        let span = ready!(TaskPoll::from(self.lease().atom_span(query, work, cancel)));
        match span {
            Some(span) => TaskPoll::Ready(Provenance {
                source: span.start..span.end,
                opaque: span.kind == kwil_core_text::compare_input::CaptureKind::Opaque,
            }),
            None => TaskPoll::Failed(WrapError::Invalid("missing source provenance").into()),
        }
    }
}

use crate::visual_rows::{
    AccountedVec, AtomKind, BuiltRow, CaretAffinity, Checkpoint, LayoutEngine, LayoutGeometry, LayoutKey, SourcePoint,
    VisualRow,
    atoms::{Mark, NewAtom, RowText, plain_cells},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

enum RowPhase {
    Line,
    Cluster,
    Payload,
    Atom,
    Clip,
    Remember,
}

/// Greedy row construction extracted from LayoutEngine::row. The only growing
/// collection is the existing admitted row atom vector; giant cluster text is
/// never retained. Whitespace rewind, tab restart and clipped atom endpoints
/// have the same coordinate meaning as the synchronous engine.
struct RowContinuation {
    cp: Checkpoint,
    line: Option<LineSpan>,
    stream: Option<GraphemeContinuation>,
    cluster: Option<Cluster>,
    payload: [u8; DISPLAY_BYTES],
    payload_done: usize,
    atoms: RowText,
    column: usize,
    whitespace_break: Option<(Mark, u64)>,
    end: u64,
    phase: RowPhase,
    credit: WorkCredit,
}
impl RowContinuation {
    fn new(engine: &mut LayoutEngine, cp: Checkpoint) -> Result<Self, WrapError> {
        let atoms = engine.row_text()?;
        Ok(Self {
            cp,
            line: None,
            stream: None,
            cluster: None,
            payload: [0; DISPLAY_BYTES],
            payload_done: 0,
            atoms,
            column: 0,
            whitespace_break: None,
            end: cp.byte,
            phase: RowPhase::Line,
            credit: WorkCredit::default(),
        })
    }
    fn poll<S: CooperativeSource>(
        &mut self,
        engine: &mut LayoutEngine,
        context: &mut TaskContext<S>,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<()> {
        let geometry = engine.key.expect("prepared key").geometry;
        loop {
            ready!(context.check(work, cancel));
            match self.phase {
                RowPhase::Line => {
                    let line = ready!(context.reader.line(&context.source, self.cp.logical_line, work, cancel));
                    if self.cp.byte < line.start || self.cp.byte > line.content_end {
                        return TaskPoll::Failed(WrapError::Invalid("checkpoint outside line content").into());
                    }
                    self.stream = match GraphemeContinuation::new(self.cp.byte, line.content_end) {
                        Ok(stream) => Some(stream),
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    self.line = Some(line);
                    self.phase = RowPhase::Cluster;
                }
                RowPhase::Cluster => {
                    let room = usize::from(geometry.columns).saturating_sub(self.column);
                    let (text, ends) = self.stream.as_ref().expect("row stream").ready_text(&context.reader, room);
                    if !text.is_empty() {
                        ready!(self.credit.poll(ReadWork::new(text.len() as u64, text.len() as u64), work, cancel));
                        let from = self.end;
                        match self.take_ready(text, ends, geometry) {
                            Ok(false) => {}
                            Ok(true) => {
                                self.phase = RowPhase::Clip;
                                continue;
                            }
                            Err(error) => return TaskPoll::Failed(error.into()),
                        }
                        if self.end != from {
                            if let Err(error) = self.stream.as_mut().expect("row stream").skip_to(self.end) {
                                return TaskPoll::Failed(error.into());
                            }
                            continue;
                        }
                    }
                    // The end of this cluster is not here yet, or its bytes are no
                    // text.
                    let cluster = ready!(self.stream.as_mut().expect("row stream").poll(
                        &mut context.reader,
                        &context.source,
                        work,
                        cancel
                    ));
                    let Some(cluster) = cluster else {
                        self.phase = RowPhase::Clip;
                        continue;
                    };
                    self.payload_done = 0;
                    self.payload = [0; DISPLAY_BYTES];
                    self.cluster = Some(cluster);
                    self.phase = RowPhase::Payload;
                }
                RowPhase::Payload => {
                    let cluster = self.cluster.as_ref().expect("row cluster");
                    let length = cluster.source.end - cluster.source.start;
                    let wanted = if cluster.opaque || length > DISPLAY_BYTES as u64 {
                        0
                    } else if cluster.valid {
                        length as usize
                    } else {
                        1
                    };
                    while self.payload_done < wanted {
                        self.payload[self.payload_done] = match ready!(context.reader.byte(
                            &context.source,
                            cluster.source.start + self.payload_done as u64,
                            work,
                            cancel
                        )) {
                            Some(value) => value,
                            None => return TaskPoll::Failed(WrapError::Invalid("missing payload byte").into()),
                        };
                        self.payload_done += 1;
                    }
                    self.phase = RowPhase::Atom;
                }
                RowPhase::Atom => {
                    // Fixed <=256-byte payload scans. No source access is covered
                    // by this credit.
                    let bytes = (self.payload_done * 5 + 1) as u64;
                    ready!(self.credit.poll(ReadWork::new(bytes, self.payload_done as u64 + 1), work, cancel));
                    let cluster = self.cluster.as_ref().expect("row cluster");
                    let atom = match atom_from_payload(cluster, self.payload, self.payload_done, self.column, geometry)
                    {
                        Ok(atom) => atom,
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    self.phase = match self.place(&atom, geometry) {
                        Ok(full) => {
                            if full {
                                RowPhase::Clip
                            } else {
                                RowPhase::Cluster
                            }
                        }
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                }
                RowPhase::Clip => {
                    if self.end == self.cp.byte && self.cp.byte != self.line.expect("row line").content_end {
                        return TaskPoll::Failed(WrapError::Invalid("wrap failed to advance").into());
                    }
                    self.phase = RowPhase::Remember;
                }
                RowPhase::Remember => {
                    // Checkpoint storage is capped at 4096 records. Include the
                    // full search/eviction and possible replacement overlap.
                    let count = engine.checkpoints.len() as u64;
                    ready!(self.credit.poll(
                        ReadWork::new((count * 3 + 1) * size_of::<Checkpoint>() as u64, count + 1),
                        work,
                        cancel
                    ));
                    if let Err(error) = engine.remember(self.cp) {
                        return TaskPoll::Failed(error.into());
                    }
                    return TaskPoll::Ready(());
                }
            }
        }
    }
    /// Puts an atom into the row. True if the row is full, with or without it.
    fn place(&mut self, atom: &NewAtom, geometry: LayoutGeometry) -> Result<bool, WrapError> {
        let columns = usize::from(geometry.columns);
        let next_column = usize::from(atom.cells.end);
        if next_column > columns && !self.atoms.is_empty() {
            if !atom.whitespace
                && let Some((mark, byte)) = self.whitespace_break
            {
                self.atoms.back_to(mark);
                self.end = byte;
            }
            return Ok(true);
        }
        self.end = atom.source.end;
        self.column = next_column;
        self.atoms.push(atom)?;
        if atom.whitespace {
            self.whitespace_break = Some((self.atoms.mark(), self.end));
        }
        Ok(self.column > columns)
    }
    /// Takes the clusters of `text`, which starts with one, as many as fit into
    /// the row. The character behind a cluster decides where it ends, so the last
    /// one stays, unless the line `ends` with it. True if the row is full.
    fn take_ready(&mut self, text: &str, ends: bool, geometry: LayoutGeometry) -> Result<bool, WrapError> {
        let mut rest = text;
        while !rest.is_empty() {
            let plain = plain_start(rest, ends, usize::from(geometry.columns).saturating_sub(self.column));
            if !plain.is_empty() {
                self.take_plain(plain)?;
                rest = &rest[plain.len()..];
                continue;
            }
            let first = rest.graphemes(true).next().expect("text");
            if first.len() == rest.len() && !ends {
                break;
            }
            let source = self.end..self.end + first.len() as u64;
            let mut payload = [0; DISPLAY_BYTES];
            let shown = if first.len() > DISPLAY_BYTES { "" } else { first };
            payload[..shown.len()].copy_from_slice(shown.as_bytes());
            let cluster = Cluster { source, valid: true, opaque: false };
            let atom = atom_from_payload(&cluster, payload, shown.len(), self.column, geometry)?;
            if self.place(&atom, geometry)? {
                return Ok(true);
            }
            rest = &rest[first.len()..];
        }
        Ok(false)
    }
    /// Characters that need no cluster search, as many as fit into the row.
    fn take_plain(&mut self, text: &str) -> Result<(), WrapError> {
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            // A stretch of ASCII up to and including its last space, then the
            // rest of it; any other character by itself.
            let ascii = rest.bytes().position(|byte| !byte.is_ascii()).unwrap_or(rest.len());
            let (part, bytes) = match rest[..ascii].rfind(' ') {
                Some(space) => (&rest[..=space], 1),
                None if ascii > 0 => (&rest[..ascii], 1),
                None => (&rest[..first.len_utf8()], first.len_utf8()),
            };
            let cells = if ascii > 0 { 1 } else { plain_cells(first).expect("plain character") };
            self.atoms.push_plain(part, bytes, cells)?;
            self.end += part.len() as u64;
            self.column += part.len() / bytes * usize::from(cells);
            if part.ends_with(char::is_whitespace) {
                self.whitespace_break = Some((self.atoms.mark(), self.end));
            }
            rest = &rest[part.len()..];
        }
        Ok(())
    }
    fn into_row(self, columns: u16) -> BuiltRow {
        let line = self.line.expect("completed row");
        let row = VisualRow {
            logical_line: self.cp.logical_line,
            source_coverage: self.cp.byte..self.end,
            continuation: self.cp.byte != line.start,
            hard_line_end: self.end == line.content_end,
            ordinal_in_line: self.cp.ordinal,
            runs: 0..0,
            text: 0..0,
        };
        BuiltRow { row, text: self.atoms, columns }
    }
}

/// The plain characters at the start of `text` that fit into this many cells.
/// Each is a cluster of its own, because the one behind it is plain too or the
/// line `ends` there.
fn plain_start(text: &str, ends: bool, columns: usize) -> &str {
    let (mut taken, mut cells) = (0, 0);
    let mut characters = text.char_indices().peekable();
    while let Some((at, character)) = characters.next() {
        let Some(width) = plain_cells(character) else { break };
        let followed = characters.peek().map_or(ends, |(_, next)| plain_cells(*next).is_some());
        cells += usize::from(width);
        if !followed || cells > columns {
            break;
        }
        taken = at + character.len_utf8();
    }
    &text[..taken]
}

fn atom_from_payload(
    cluster: &Cluster,
    mut payload: [u8; DISPLAY_BYTES],
    payload_length: usize,
    column: usize,
    geometry: LayoutGeometry,
) -> Result<NewAtom, WrapError> {
    let mut length = payload_length as u16;
    let mut kind = AtomKind::Normal;
    let mut byte_exact = cluster.valid;
    let (width, whitespace, tab) = if cluster.opaque || cluster.source.end - cluster.source.start > DISPLAY_BYTES as u64
    {
        payload[0] = b'?';
        length = 1;
        kind = AtomKind::Opaque;
        byte_exact = false;
        (1, false, false)
    } else if !cluster.valid {
        const HEX: &[u8] = b"0123456789ABCDEF";
        let byte = payload[0];
        payload[..4].copy_from_slice(&[b'\\', b'x', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]]);
        length = 4;
        kind = AtomKind::InvalidByte;
        byte_exact = false;
        (4, false, false)
    } else {
        let text = std::str::from_utf8(&payload[..usize::from(length)])
            .map_err(|_| WrapError::Invalid("non-UTF8 prepared cluster"))?;
        if text == "\t" {
            (usize::from(geometry.tab_size) - column % usize::from(geometry.tab_size), true, true)
        } else if text.chars().any(char::is_control) {
            const HEX: &[u8] = b"0123456789ABCDEF";
            let byte = payload[0];
            payload[..4].copy_from_slice(&[b'\\', b'x', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]]);
            length = 4;
            byte_exact = false;
            (4, false, false)
        } else {
            (UnicodeWidthStr::width(text).max(1), text.chars().all(char::is_whitespace), false)
        }
    };
    let end = column.checked_add(width).ok_or(WrapError::Admission("cell overflow"))?;
    Ok(NewAtom {
        source: cluster.source.clone(),
        cells: column as u16..end.min(u16::MAX as usize) as u16,
        kind,
        payload,
        payload_len: length,
        whitespace,
        tab,
        byte_exact,
    })
}

enum SeekKind {
    Locate(SourcePoint),
    Next(VisualRow),
    Previous(VisualRow),
}
enum SeekPhase {
    Start,
    Rank,
    PreviousLine,
    Line,
    Checkpoints,
    Build,
    Decide,
    Done,
}
struct SeekContinuation<S: CooperativeSource> {
    kind: SeekKind,
    point: Option<SourcePoint>,
    rank: Option<S::RankQuery>,
    logical: u64,
    cp: Option<Checkpoint>,
    checkpoint_index: usize,
    building: Option<RowContinuation>,
    result: Option<BuiltRow>,
    phase: SeekPhase,
    credit: WorkCredit,
}

use crate::visual_rows::{
    BudgetState, CursorSet, LayoutPage, MAX_OVERSCAN, MAX_PAGE_BYTES, MAX_ROWS, MAX_SYNTAX_WINDOWS, NavigationCommand,
    NavigationFence, ResolvedNavigation, Run, TopAnchor, VisualMotion,
};

pub enum TaskRequest {
    Fill {
        key: LayoutKey,
        anchor: TopAnchor,
    },
    Scroll {
        key: LayoutKey,
        anchor: TopAnchor,
        delta: i64,
    },
    /// The page from `top` on. If it does not show `reveal`, it moves by as
    /// little as needed: that row becomes the first or the last one.
    Show {
        key: LayoutKey,
        top: PageTop,
        reveal: Option<SourcePoint>,
    },
    /// `top` is the page on screen; it moves only if the main cursor leaves it.
    /// Without one the page starts at the main cursor.
    Navigate {
        fence: NavigationFence,
        expected: CursorSet,
        command: NavigationCommand,
        top: Option<TopAnchor>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTop {
    Anchor(TopAnchor),
    /// The same place in the text after an edit moved its bytes: a logical
    /// line, and how far into it the page starts.
    Line {
        line: u64,
        offset: u64,
    },
}
impl TaskRequest {
    fn key(&self) -> LayoutKey {
        match self {
            Self::Fill { key, .. } | Self::Scroll { key, .. } | Self::Show { key, .. } => *key,
            Self::Navigate { fence, .. } => fence.key,
        }
    }
}
/// One exact page owner plus optional navigation-only ownership. Constructors
/// are private: a navigation result never creates a second page slot. A wrong
/// extraction returns this COMPLETE carrier, including its header admission.
#[must_use]
pub struct TaskOutput {
    page: LayoutPage,
    navigation: Option<NavigationOutput>,
    _header: MetadataReservation,
}
struct NavigationOutput {
    fence: NavigationFence,
    expected: CursorSet,
    targets: CursorSet,
    header: crate::visual_rows::AllocationCharge,
}
impl TaskOutput {
    fn page(page: LayoutPage, header: MetadataReservation) -> Self {
        Self { page, navigation: None, _header: header }
    }
    fn navigation(page: LayoutPage, navigation: NavigationOutput, header: MetadataReservation) -> Self {
        Self { page, navigation: Some(navigation), _header: header }
    }
    pub fn into_page(self) -> ControlFlow<Self, LayoutPage> {
        if self.navigation.is_some() {
            return ControlFlow::Break(self);
        }
        ControlFlow::Continue(self.page)
    }
    pub fn into_navigation(mut self) -> ControlFlow<Self, ResolvedNavigation> {
        let Some(navigation) = self.navigation.take() else { return ControlFlow::Break(self) };
        ControlFlow::Continue(ResolvedNavigation {
            fence: navigation.fence,
            expected: navigation.expected,
            targets: navigation.targets,
            reveal: self.page,
            _header: navigation.header,
        })
    }
}
#[must_use]
pub struct TaskRefusal<S> {
    pub engine: LayoutEngine,
    pub source: S,
    pub request: TaskRequest,
    pub error: WrapError,
}
#[must_use]
pub enum TaskStep {
    Pending,
    Ready,
    Cancelled,
    Failed(TaskError),
}
enum TaskPhase {
    Start,
    TopLine(u64, u64),
    ScrollLocate,
    ScrollMove,
    NavigationStart,
    NavigationLocate,
    NavigationGoal,
    NavigationMove,
    NavigationTarget,
    NavigationNormalize,
    FillStart,
    FillLocate,
    FillAppend,
    FillNext,
    Reveal,
    RevealLocate(SourcePoint),
    Syntax,
    Finish,
    Done,
}

/// ONE owned operation on the existing worker. No task step borrows a source
/// from a temporary stack frame. Terminal outcomes retain the complete task;
/// only explicit worker settlement extracts its engine/source/request/output.
/// Relative FIFO and desired-fill replacement stay with the existing host.
#[must_use]
pub struct VisualTask<S: CooperativeSource> {
    owner: AccountedVec<VisualTaskState<S>>,
    _header: MetadataReservation,
}

// This is the one heap-resident worker owner. TaskBytes removed every large
// inline byte window BEFORE placing this state on the heap: construction and
// settlement therefore also avoid temporary 64/128 KiB stack values.
struct VisualTaskState<S: CooperativeSource> {
    engine: LayoutEngine,
    context: TaskContext<S>,
    request: Option<TaskRequest>,
    output: Option<TaskOutput>,
    key: LayoutKey,
    anchor: TopAnchor,
    phase: TaskPhase,
    reveal: Option<SourcePoint>,
    seek: Option<SeekContinuation<S>>,
    row: Option<BuiltRow>,
    page: Option<LayoutPage>,
    targets: Option<CursorSet>,
    cursor: usize,
    goal: u16,
    remaining: u64,
    credit: WorkCredit,
}
impl LayoutEngine {
    /// Admission is source-free and returns all supplied owners on refusal.
    /// ROOT may expose convenience begin_fill/scroll/navigate wrappers around
    /// this single constructor; no alternate wrapping implementation is needed.
    pub fn begin_task<S: CooperativeSource>(
        self,
        source: S,
        request: TaskRequest,
    ) -> ControlFlow<TaskRefusal<S>, VisualTask<S>> {
        let key = request.key();
        let metadata = source.metadata();
        if let Err(error) = key.validate() {
            return ControlFlow::Break(TaskRefusal { engine: self, source, request, error });
        }
        if key.source != metadata.identity || metadata.line_count == 0 {
            return ControlFlow::Break(TaskRefusal { engine: self, source, request, error: WrapError::Stale });
        }
        let Some(bytes) = size_of::<VisualTask<S>>()
            .checked_mul(3)
            .and_then(|bytes| bytes.checked_add(3 * size_of::<VisualTaskState<S>>()))
        else {
            return ControlFlow::Break(TaskRefusal {
                engine: self,
                source,
                request,
                error: WrapError::Admission("task header overflow"),
            });
        };
        let header = match self.budget.reserve_metadata(bytes) {
            Ok(header) => header,
            Err(error) => return ControlFlow::Break(TaskRefusal { engine: self, source, request, error }),
        };
        // Reserve and allocate the entire resident state BEFORE constructing it
        // or moving source/request into it. Every refusal below returns the
        // originals; the temporary empty heap owner unwinds its own charge.
        let mut owner = match AccountedVec::new(&self.budget, 1, size_of::<VisualTaskState<S>>()) {
            Ok(owner) => owner,
            Err(error) => return ControlFlow::Break(TaskRefusal { engine: self, source, request, error }),
        };
        if let Err(error) = owner.reserve_len(1) {
            return ControlFlow::Break(TaskRefusal { engine: self, source, request, error });
        }
        let context = match TaskContext::try_new(source, &self.budget, self.chunk_limit) {
            Ok(context) => context,
            Err(Refused { source, error }) => {
                return ControlFlow::Break(TaskRefusal { engine: self, source, request, error });
            }
        };
        let mut engine = self;
        if engine.key != Some(key) {
            engine.checkpoints.data.clear();
            engine.key = Some(key);
        }
        let anchor = match &request {
            TaskRequest::Fill { anchor, .. } | TaskRequest::Scroll { anchor, .. } => *anchor,
            TaskRequest::Show { top: PageTop::Anchor(anchor), .. } => *anchor,
            TaskRequest::Show { .. } | TaskRequest::Navigate { .. } => TopAnchor::default(),
        };
        owner.data.push(VisualTaskState {
            engine,
            context,
            request: Some(request),
            output: None,
            key,
            anchor,
            phase: TaskPhase::Start,
            reveal: None,
            seek: None,
            row: None,
            page: None,
            targets: None,
            cursor: 0,
            goal: 0,
            remaining: 0,
            credit: WorkCredit::default(),
        });
        ControlFlow::Continue(VisualTask { owner, _header: header })
    }
}
impl<S: CooperativeSource> VisualTask<S> {
    pub fn metadata(&self) -> SourceMetadata {
        self.owner.data[0].context.metadata
    }
    pub fn read_bytes(&self) -> u64 {
        self.owner.data[0].context.reader.read_bytes()
    }
    pub fn step(&mut self, mut work: ReadWork, cancel: &AtomicBool) -> TaskStep {
        match self.owner.data[0].poll(&mut work, cancel) {
            TaskPoll::Pending => TaskStep::Pending,
            TaskPoll::Ready(()) => TaskStep::Ready,
            TaskPoll::Cancelled => TaskStep::Cancelled,
            TaskPoll::Failed(error) => TaskStep::Failed(error),
        }
    }
    /// Worker-only, including failure/cancellation/refusal settlement. On
    /// navigation success expected cursor ownership moves into the result;
    /// otherwise the exact unconsumed request is returned for retry/reporting.
    pub fn into_parts(mut self) -> (LayoutEngine, S, Option<TaskRequest>, Option<TaskOutput>) {
        let mut state = self.owner.data.pop().expect("owned task state");
        state.engine.page_allocation = None;
        (state.engine, state.context.into_source(), state.request, state.output)
    }
    /// Fixed source-level stack envelope for ROOT's debug validation. Payload
    /// capacities are separate admitted heap allocations, never part of these
    /// sizes. No consuming step returns a task-sized enum anymore.
    pub fn stack_envelope() -> TaskStackEnvelope {
        TaskStackEnvelope {
            owner: size_of::<Self>(),
            state: size_of::<VisualTaskState<S>>(),
            reader: size_of::<ReaderContinuation<S>>(),
            read_query: size_of::<S::ReadQuery>(),
            status: size_of::<TaskStep>(),
        }
    }
}
#[derive(Debug)]
pub struct TaskStackEnvelope {
    pub owner: usize,
    pub state: usize,
    pub reader: usize,
    pub read_query: usize,
    pub status: usize,
}
impl<S: CooperativeSource> VisualTaskState<S> {
    fn seek(&mut self, kind: impl FnOnce() -> SeekKind, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<()> {
        if self.seek.is_none() {
            self.seek = Some(SeekContinuation::new(kind()));
        }
        self.seek.as_mut().expect("active seek").poll(&mut self.engine, &mut self.context, work, cancel)
    }
    fn take_seek(&mut self) -> Option<BuiltRow> {
        self.seek.take().expect("completed seek").result
    }
    fn command(&self) -> NavigationCommand {
        match self.request.as_ref().expect("navigation request") {
            TaskRequest::Navigate { command, .. } => *command,
            _ => unreachable!("navigation phase"),
        }
    }
    fn poll(&mut self, work: &mut ReadWork, cancel: &AtomicBool) -> TaskPoll<()> {
        loop {
            ready!(self.context.check(work, cancel));
            match self.phase {
                TaskPhase::Start => match self.request.as_ref().expect("task request") {
                    TaskRequest::Fill { .. } => self.phase = TaskPhase::FillStart,
                    TaskRequest::Show { top, reveal, .. } => {
                        self.reveal = *reveal;
                        self.phase = match top {
                            PageTop::Anchor(_) => TaskPhase::FillStart,
                            PageTop::Line { line, offset } => TaskPhase::TopLine(*line, *offset),
                        };
                    }
                    TaskRequest::Scroll { delta, .. } => {
                        self.remaining = delta.unsigned_abs();
                        self.phase =
                            if self.key.geometry.is_empty() { TaskPhase::FillStart } else { TaskPhase::ScrollLocate };
                    }
                    TaskRequest::Navigate { .. } => {
                        if self.key.geometry.is_empty() {
                            return TaskPoll::Failed(WrapError::Invalid("navigation in empty geometry").into());
                        }
                        self.phase = TaskPhase::NavigationStart;
                    }
                },
                TaskPhase::TopLine(line, offset) => {
                    let logical = line.min(self.context.metadata.line_count - 1);
                    let span = ready!(self.context.reader.line(&self.context.source, logical, work, cancel));
                    let offset = if logical == line { offset } else { 0 };
                    let byte = span.start.saturating_add(offset).min(span.content_end);
                    self.anchor = TopAnchor { source_byte: byte, ..TopAnchor::default() };
                    self.phase = TaskPhase::FillStart;
                }
                TaskPhase::ScrollLocate => {
                    let point = SourcePoint { byte: self.anchor.source_byte, affinity: self.anchor.affinity };
                    ready!(self.seek(|| SeekKind::Locate(point), work, cancel));
                    self.row = self.take_seek();
                    self.phase = TaskPhase::ScrollMove;
                }
                TaskPhase::ScrollMove => {
                    if self.remaining == 0 {
                        self.anchor.source_byte = self.row.as_ref().expect("scroll row").row.source_coverage.start;
                        self.anchor.affinity = CaretAffinity::Downstream;
                        self.row = None;
                        self.phase = TaskPhase::FillStart;
                        continue;
                    }
                    let row = self.row.as_ref().expect("scroll row").row.clone();
                    let forward = matches!(self.request, Some(TaskRequest::Scroll { delta, .. }) if delta > 0);
                    ready!(self.seek(
                        || if forward { SeekKind::Next(row) } else { SeekKind::Previous(row) },
                        work,
                        cancel
                    ));
                    match self.take_seek() {
                        Some(row) => {
                            self.row = Some(row);
                            self.remaining -= 1;
                        }
                        None => self.remaining = 0,
                    }
                }
                TaskPhase::NavigationStart => {
                    let expected = match self.request.as_ref().expect("navigation request") {
                        TaskRequest::Navigate { expected, .. } => expected,
                        _ => unreachable!(),
                    };
                    ready!(self.credit.poll(
                        ReadWork::new(
                            (expected.cursors.len() * size_of::<crate::visual_rows::VisualCursor>()) as u64,
                            expected.cursors.len() as u64
                        ),
                        work,
                        cancel
                    ));
                    self.targets = match CursorSet::new(&self.engine.budget, expected.cursors(), expected.primary) {
                        Ok(targets) => Some(targets),
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    self.phase = TaskPhase::NavigationLocate;
                }
                TaskPhase::NavigationLocate => {
                    let targets = self.targets.as_ref().expect("navigation targets");
                    if self.cursor == targets.cursors.len() {
                        self.phase = TaskPhase::NavigationNormalize;
                        continue;
                    }
                    let target = targets.cursors[self.cursor];
                    if target.head > self.context.metadata.len || target.anchor > self.context.metadata.len {
                        return TaskPoll::Failed(WrapError::Invalid("cursor outside source").into());
                    }
                    ready!(self.seek(
                        || SeekKind::Locate(SourcePoint { byte: target.head, affinity: target.head_affinity }),
                        work,
                        cancel
                    ));
                    self.row = self.take_seek();
                    self.goal = self.row.as_ref().expect("navigation row").atoms().last().map_or(0, |a| a.cells.end);
                    self.phase = TaskPhase::NavigationGoal;
                }
                TaskPhase::NavigationGoal => {
                    let target = self.targets.as_ref().expect("targets").cursors[self.cursor];
                    let row = self.row.as_ref().expect("navigation row");
                    let cells = u64::from(self.key.geometry.columns) + 1;
                    ready!(self.credit.poll(ReadWork::new(cells, cells), work, cancel));
                    for atom in row.atoms() {
                        if target.head > atom.source.start && target.head < atom.source.end {
                            self.goal = match atom.known_caret_cell(target.head) {
                                Some(goal) => goal,
                                None => {
                                    return TaskPoll::Failed(
                                        WrapError::Invalid("cursor has no exact prepared scalar boundary").into(),
                                    );
                                }
                            };
                            break;
                        }
                        if target.head == atom.source.start {
                            self.goal = atom.cells.start;
                            break;
                        }
                    }
                    self.goal = target.desired_cell.unwrap_or(self.goal);
                    let command = self.command();
                    self.remaining = u64::from(command.count.max(1))
                        * if matches!(command.motion, VisualMotion::PageUp | VisualMotion::PageDown) {
                            u64::from(self.key.geometry.rows)
                        } else {
                            1
                        };
                    self.phase = TaskPhase::NavigationMove;
                }
                TaskPhase::NavigationMove => {
                    if self.remaining == 0 {
                        self.phase = TaskPhase::NavigationTarget;
                        continue;
                    }
                    let row = self.row.as_ref().expect("navigation row").row.clone();
                    let forward = matches!(self.command().motion, VisualMotion::Down | VisualMotion::PageDown);
                    ready!(self.seek(
                        || if forward { SeekKind::Next(row) } else { SeekKind::Previous(row) },
                        work,
                        cancel
                    ));
                    match self.take_seek() {
                        Some(row) => {
                            self.row = Some(row);
                            self.remaining -= 1;
                        }
                        None => self.remaining = 0,
                    }
                }
                TaskPhase::NavigationTarget => {
                    let row = self.row.as_ref().expect("navigation row");
                    let mut point =
                        SourcePoint { byte: row.row.source_coverage.end, affinity: CaretAffinity::Upstream };
                    let cells = u64::from(self.key.geometry.columns) + 1;
                    ready!(self.credit.poll(ReadWork::new(cells, cells), work, cancel));
                    if let Some(atom) = row.atoms().iter().find(|atom| self.goal < atom.cells.end) {
                        point = SourcePoint { byte: atom.source.start, affinity: CaretAffinity::Downstream };
                    }
                    let extend = self.command().extend;
                    let target = &mut self.targets.as_mut().expect("targets").cursors.data[self.cursor];
                    target.head = point.byte;
                    target.head_affinity = point.affinity;
                    target.desired_cell = Some(self.goal);
                    if !extend {
                        target.anchor = point.byte;
                        target.anchor_affinity = point.affinity;
                    }
                    self.cursor += 1;
                    self.row = None;
                    self.phase = TaskPhase::NavigationLocate;
                }
                TaskPhase::NavigationNormalize => {
                    let targets = self.targets.as_ref().expect("targets");
                    let count = targets.cursors.len() as u64;
                    // Existing normalization is bounded by MAX_CURSORS=4096.
                    // Fund its sort, merge and old+new copies explicitly. It
                    // performs no source work and is not an unlimited bridge.
                    let visits = count * (u64::from(u64::BITS - count.leading_zeros()) + 8) * 4;
                    ready!(self.credit.poll(
                        ReadWork::new(visits * size_of::<crate::visual_rows::VisualCursor>() as u64, visits),
                        work,
                        cancel
                    ));
                    let normalized = match targets.normalized(&self.engine.budget) {
                        Ok(value) => value,
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    let primary = normalized.cursors[normalized.primary];
                    let point = SourcePoint { byte: primary.head, affinity: primary.head_affinity };
                    let top = match &self.request {
                        Some(TaskRequest::Navigate { top, .. }) => *top,
                        _ => None,
                    };
                    self.reveal = top.map(|_| point);
                    self.anchor = top.unwrap_or(TopAnchor {
                        source_byte: point.byte,
                        affinity: point.affinity,
                        intra_row_offset: 0,
                    });
                    self.targets = Some(normalized);
                    self.phase = TaskPhase::FillStart;
                }
                TaskPhase::FillStart => {
                    let aggregate_metadata = size_of::<BudgetState>() + 2 * size_of::<usize>();
                    let header = match self.engine.budget.reserve(size_of::<LayoutPage>() + aggregate_metadata) {
                        Ok(value) => value,
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    let aggregate = AllocationBudget::new(MAX_PAGE_BYTES);
                    let page = (|| -> Result<LayoutPage, WrapError> {
                        Ok(LayoutPage {
                            key: self.key,
                            anchor: self.anchor,
                            rows: AccountedVec::with_aggregate(
                                &self.engine.budget,
                                &aggregate,
                                MAX_ROWS + 2 * MAX_OVERSCAN,
                                MAX_PAGE_BYTES,
                            )?,
                            runs: AccountedVec::with_aggregate(
                                &self.engine.budget,
                                &aggregate,
                                MAX_PAGE_BYTES,
                                MAX_PAGE_BYTES,
                            )?,
                            text: AccountedVec::with_aggregate(
                                &self.engine.budget,
                                &aggregate,
                                MAX_PAGE_BYTES,
                                MAX_PAGE_BYTES,
                            )?,
                            syntax: AccountedVec::with_aggregate(
                                &self.engine.budget,
                                &aggregate,
                                MAX_SYNTAX_WINDOWS,
                                MAX_SYNTAX_WINDOWS * size_of::<Range<u64>>(),
                            )?,
                            at_start: false,
                            at_end: false,
                            top_offset: 0,
                            _header: header,
                            _aggregate_header: aggregate.reserve(size_of::<LayoutPage>())?,
                        })
                    })();
                    self.page = match page {
                        Ok(page) => Some(page),
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    self.engine.page_allocation = Some(aggregate);
                    self.phase = if self.key.geometry.is_empty() { TaskPhase::Finish } else { TaskPhase::FillLocate };
                }
                TaskPhase::FillLocate => {
                    let point = SourcePoint { byte: self.anchor.source_byte, affinity: self.anchor.affinity };
                    ready!(self.seek(|| SeekKind::Locate(point), work, cancel));
                    self.row = self.take_seek();
                    let page = self.page.as_mut().expect("fill page");
                    let row = &self.row.as_ref().expect("fill row").row;
                    page.top_offset = self
                        .context
                        .reader
                        .line_cache
                        .filter(|(line, _)| *line == row.logical_line)
                        .map_or(0, |(_, line)| row.source_coverage.start - line.start);
                    page.anchor.source_byte = self.row.as_ref().expect("fill row").row.source_coverage.start;
                    page.anchor.affinity = CaretAffinity::Downstream;
                    page.at_start = page.anchor.source_byte == 0;
                    self.phase = TaskPhase::FillAppend;
                }
                TaskPhase::FillAppend => {
                    let row = self.row.as_ref().expect("fill row");
                    let page = self.page.as_mut().expect("fill page");
                    let bytes = row.text.runs.len() * size_of::<Run>() + row.text.text.len();
                    // What is there may have to move once when it grows.
                    let moved = page.runs.len() * size_of::<Run>() + page.text.len();
                    let grows = page.runs.data.capacity() - page.runs.len() < row.text.runs.len()
                        || page.text.data.capacity() - page.text.len() < row.text.text.len();
                    let bytes = bytes + if grows { moved } else { 0 };
                    ready!(self.credit.poll(ReadWork::new(bytes as u64 + 1, 1), work, cancel));
                    if let Err(error) = page.append(row) {
                        return TaskPoll::Failed(error.into());
                    }
                    self.engine.spare = self.row.take().map(|row| row.text);
                    let last = page.rows.last().expect("appended row");
                    if last.hard_line_end && last.logical_line + 1 == self.context.metadata.line_count {
                        page.at_end = true;
                    }
                    self.phase = if page.at_end || page.rows.len() == usize::from(self.key.geometry.rows) {
                        TaskPhase::Reveal
                    } else {
                        TaskPhase::FillNext
                    };
                }
                TaskPhase::FillNext => {
                    let last = self.page.as_ref().expect("fill page").rows.last().expect("last fill row").clone();
                    ready!(self.seek(|| SeekKind::Next(last), work, cancel));
                    self.row = self.take_seek();
                    if self.row.is_none() {
                        return TaskPoll::Failed(WrapError::Invalid("missing next visual row").into());
                    }
                    self.phase = TaskPhase::FillAppend;
                }
                TaskPhase::Reveal => {
                    let page = self.page.as_ref().expect("fill page");
                    let Some(point) = self.reveal.take().filter(|point| page.row_of(*point).is_none()) else {
                        self.phase = TaskPhase::Syntax;
                        continue;
                    };
                    // Above the page it becomes the first row, below it the last.
                    let above = point.byte <= page.anchor.source_byte;
                    self.remaining = if above { 0 } else { u64::from(self.key.geometry.rows) - 1 };
                    self.page = None;
                    self.engine.page_allocation = None;
                    self.phase = TaskPhase::RevealLocate(point);
                }
                TaskPhase::RevealLocate(point) => {
                    ready!(self.seek(|| SeekKind::Locate(point), work, cancel));
                    self.row = self.take_seek();
                    self.phase = TaskPhase::ScrollMove;
                }
                TaskPhase::Syntax => {
                    let page = self.page.as_mut().expect("fill page");
                    // One pass over the runs of a bounded page, paid in full first.
                    let runs = (page.runs.len() + page.rows.len()) as u64;
                    ready!(self.credit.poll(ReadWork::new(runs * size_of::<Range<u64>>() as u64, runs), work, cancel));
                    if let Err(error) = page.find_syntax() {
                        return TaskPoll::Failed(error.into());
                    }
                    self.phase = TaskPhase::Finish;
                }
                TaskPhase::Finish => {
                    // Charge the actual carrier layout and construction/return
                    // overlap BEFORE consuming any page/request/cursor owner.
                    // This reservation travels with the output after task
                    // settlement, including through a wrong-tag extraction.
                    let output_header = match self.engine.budget.reserve_metadata(3 * size_of::<TaskOutput>()) {
                        Ok(header) => header,
                        Err(error) => return TaskPoll::Failed(error.into()),
                    };
                    if matches!(self.request, Some(TaskRequest::Navigate { .. })) {
                        let header = match self.engine.budget.reserve(size_of::<ResolvedNavigation>()) {
                            Ok(value) => value,
                            Err(error) => return TaskPoll::Failed(error.into()),
                        };
                        let Some(TaskRequest::Navigate { fence, expected, .. }) = self.request.take() else {
                            unreachable!()
                        };
                        self.output = Some(TaskOutput::navigation(
                            self.page.take().expect("reveal page"),
                            NavigationOutput {
                                fence,
                                expected,
                                targets: self.targets.take().expect("normalized targets"),
                                header,
                            },
                            output_header,
                        ));
                    } else {
                        self.output = Some(TaskOutput::page(self.page.take().expect("fill page"), output_header));
                    }
                    self.engine.page_allocation = None;
                    self.phase = TaskPhase::Done;
                }
                TaskPhase::Done => return TaskPoll::Ready(()),
            }
        }
    }
}
impl<S: CooperativeSource> SeekContinuation<S> {
    fn new(kind: SeekKind) -> Self {
        Self {
            kind,
            point: None,
            rank: None,
            logical: 0,
            cp: None,
            checkpoint_index: 0,
            building: None,
            result: None,
            phase: SeekPhase::Start,
            credit: WorkCredit::default(),
        }
    }
    fn poll(
        &mut self,
        engine: &mut LayoutEngine,
        context: &mut TaskContext<S>,
        work: &mut ReadWork,
        cancel: &AtomicBool,
    ) -> TaskPoll<()> {
        loop {
            ready!(context.check(work, cancel));
            match self.phase {
                SeekPhase::Start => match &self.kind {
                    SeekKind::Locate(point) => {
                        self.point = Some(*point);
                        self.phase = SeekPhase::Rank;
                    }
                    SeekKind::Previous(row) => {
                        if row.source_coverage.start == 0 || !row.continuation && row.logical_line == 0 {
                            self.phase = SeekPhase::Done;
                        } else if row.continuation {
                            self.point = Some(SourcePoint {
                                byte: row.source_coverage.start,
                                affinity: CaretAffinity::Upstream,
                            });
                            self.phase = SeekPhase::Rank;
                        } else {
                            self.logical = row.logical_line - 1;
                            self.phase = SeekPhase::PreviousLine;
                        }
                    }
                    SeekKind::Next(row) => {
                        if row.hard_line_end {
                            if row.logical_line + 1 == context.metadata.line_count {
                                self.phase = SeekPhase::Done;
                            } else {
                                self.logical = row.logical_line + 1;
                                self.phase = SeekPhase::Line;
                            }
                        } else {
                            self.cp = Some(Checkpoint {
                                byte: row.source_coverage.end,
                                logical_line: row.logical_line,
                                ordinal: row.ordinal_in_line + 1,
                            });
                            self.phase = SeekPhase::Build;
                        }
                    }
                },
                SeekPhase::Rank => {
                    let point = self.point.expect("seek point");
                    if point.byte > context.metadata.len {
                        return TaskPoll::Failed(WrapError::Invalid("source point outside document").into());
                    }
                    let query = self.rank.get_or_insert_with(|| context.source.new_rank_query(point.byte));
                    let rank = ready!(context.source.poll_rank(query, work, cancel));
                    if rank.line >= context.metadata.line_count {
                        return TaskPoll::Failed(WrapError::Invalid("source rank outside document").into());
                    }
                    self.logical = rank.line;
                    self.rank = None;
                    self.phase = SeekPhase::Line;
                }
                SeekPhase::PreviousLine => {
                    let line = ready!(context.reader.line(&context.source, self.logical, work, cancel));
                    self.point = Some(SourcePoint { byte: line.content_end, affinity: CaretAffinity::Upstream });
                    self.phase = SeekPhase::Rank;
                }
                SeekPhase::Line => {
                    let line = ready!(context.reader.line(&context.source, self.logical, work, cancel));
                    self.cp = Some(Checkpoint { byte: line.start, logical_line: self.logical, ordinal: 0 });
                    self.phase = if self.point.is_some() { SeekPhase::Checkpoints } else { SeekPhase::Build };
                }
                SeekPhase::Checkpoints => {
                    let point = self.point.expect("locate point");
                    while self.checkpoint_index < engine.checkpoints.len() {
                        ready!(self.credit.poll(ReadWork::new(size_of::<Checkpoint>() as u64, 1), work, cancel));
                        let cp = engine.checkpoints[self.checkpoint_index];
                        if cp.logical_line == self.logical
                            && (cp.byte < point.byte
                                || cp.byte == point.byte && point.affinity == CaretAffinity::Downstream)
                            && cp.byte >= self.cp.expect("initial checkpoint").byte
                        {
                            self.cp = Some(cp);
                        }
                        self.checkpoint_index += 1;
                    }
                    self.phase = SeekPhase::Build;
                }
                SeekPhase::Build => {
                    if self.building.is_none() {
                        self.building = match RowContinuation::new(engine, self.cp.expect("seek checkpoint")) {
                            Ok(row) => Some(row),
                            Err(error) => return TaskPoll::Failed(error.into()),
                        };
                    }
                    ready!(self.building.as_mut().expect("seek row").poll(engine, context, work, cancel));
                    self.result = Some(
                        self.building
                            .take()
                            .expect("completed seek row")
                            .into_row(engine.key.expect("prepared key").geometry.columns),
                    );
                    self.phase = SeekPhase::Decide;
                }
                SeekPhase::Decide => {
                    let row = &self.result.as_ref().expect("located row").row;
                    if let Some(point) = self.point
                        && !(point.byte < row.source_coverage.end
                            || row.hard_line_end
                            || point.byte == row.source_coverage.end && point.affinity == CaretAffinity::Upstream)
                    {
                        self.cp = Some(Checkpoint {
                            byte: row.source_coverage.end,
                            logical_line: row.logical_line,
                            ordinal: row.ordinal_in_line + 1,
                        });
                        self.result = None;
                        self.phase = SeekPhase::Build;
                    } else {
                        self.phase = SeekPhase::Done;
                    }
                }
                SeekPhase::Done => return TaskPoll::Ready(()),
            }
        }
    }
}

#[cfg(test)]
#[path = "visual_task_tests.rs"]
mod tests;
