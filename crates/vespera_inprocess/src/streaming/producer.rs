//! Request-body producer for the bidirectional streaming paths: the
//! channel-backed request [`Body`](axum::body::Body), the lazily spawned
//! `spawn_blocking` producer that pulls host chunks into it, the RAII
//! request-source closer, and the bounded producer join.
//!
//! Split out of `streaming.rs` to keep that file within the 1000-line cap.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{AcquireError, Semaphore, SemaphorePermit};

use bytes::Bytes;
use http_body::{Body as HttpBody, Frame};

use super::empty_pull::{EmptyPullBackoff, MAX_EMPTY_WAIT};
use super::shared::BidiShared;
use super::{RequestChunk, StreamAbort};
use crate::config::{effective_streaming_channel_capacity, max_streaming_request_producers};
use crate::park::Parker;

/// Process-wide request-producer slots ([`max_streaming_request_producers`];
/// uncapped = [`Semaphore::MAX_PERMITS`]).  Built on the first body, after
/// which the cap is fixed like every other knob.  A `'static` semaphore: a
/// permit is a plain borrow, no reference count is touched per producer.
static PRODUCER_SLOTS: OnceLock<Semaphore> = OnceLock::new();

fn producer_slots() -> &'static Semaphore {
    PRODUCER_SLOTS
        .get_or_init(|| Semaphore::new(producer_permits(max_streaming_request_producers())))
}

/// Semaphore permits for a producer cap (`0` = unlimited).
pub(super) const fn producer_permits(max: usize) -> usize {
    match max {
        0 => Semaphore::MAX_PERMITS,
        n if n > Semaphore::MAX_PERMITS => Semaphore::MAX_PERMITS,
        n => n,
    }
}

type SlotPermit = SemaphorePermit<'static>;
type PermitFuture = Pin<Box<dyn Future<Output = Result<SlotPermit, AcquireError>> + Send>>;

/// How long a finished bidirectional dispatch waits for the request
/// producer to exit after the request source was closed.
///
/// The join exists so the host can safely reuse (or recycle) the request
/// source and its chunk buffer once the dispatch returns: a producer that
/// is still inside `InputStream.read` would otherwise race the next
/// request on the same pooled stream / buffer.  The close hook normally
/// unblocks a parked read immediately, but a host stream whose `close()`
/// does NOT interrupt a read blocked on another thread would previously
/// hang the dispatch (and the Java caller) forever.  After this grace the
/// producer is **detached**: it keeps its own `Arc`s (pull closure, source
/// and buffer refs) alive until it exits on its own, the response is
/// returned, and the JNI layer — which observes whether the pull closure
/// was released — discards (rather than reuses) the still-leased chunk
/// buffer.  Requires the Tokio time driver only on this slow path (a
/// producer that already finished is joined without a timer).
pub const REQUEST_PRODUCER_JOIN_GRACE: Duration = Duration::from_secs(2);

/// Spin hints [`join_request_producer`] spends watching a producer that has
/// not finished yet before it arms the [`REQUEST_PRODUCER_JOIN_GRACE`] timer.
const PRODUCER_EXIT_SPINS: u32 = 128;

/// RAII guard that closes the request body source **exactly once** if the
/// request producer was started. `bidirectional_streaming_inner` uses it so
/// the close runs on every exit path, including a panic that unwinds out of
/// the handler or the response-body poll — the JNI boundary's `catch_unwind`
/// would otherwise turn the panic into a 500 and skip the explicit close,
/// leaking a producer parked in a blocking source read.  Borrows the
/// dispatch's shared state (no reference count of its own).
pub struct RequestSourceCloser<'a, C: FnOnce()> {
    shared: &'a BidiShared,
    close: Option<C>,
}

impl<'a, C: FnOnce()> RequestSourceCloser<'a, C> {
    pub const fn new(shared: &'a BidiShared, close: C) -> Self {
        Self {
            shared,
            close: Some(close),
        }
    }

    /// Close the request source iff it was read — the producer was started,
    /// or the source was pulled inline (`inline_pull.rs`). Idempotent: the
    /// close hook is consumed on the first call, so later calls (including the
    /// one in `Drop`) are no-ops. If the source was never read the hook is
    /// dropped uncalled — there is nothing to close.
    ///
    /// The hook runs under `catch_unwind`: `close_if_started` is also invoked
    /// from `Drop`, which can run while a panic is already unwinding out of the
    /// handler or the response-body poll, where a hook panic would be a
    /// double-panic → process `abort()` (taking the host JVM down with it). The
    /// close is best-effort cleanup (unblock a producer parked in a blocking
    /// read) that runs only AFTER the response is fully drained, so a panicking
    /// hook is contained rather than allowed to abort the process or fail an
    /// already-produced response.
    ///
    /// The first call also marks the dispatch **finished**
    /// ([`BidiShared::finish`]): a request body that outlived the dispatch
    /// (moved into a detached `tokio::spawn` task) never starts the producer
    /// afterwards — its next poll fails with [`StreamAbort`] instead of calling
    /// a host source whose caller frame (e.g. the Java `InputStream` of a
    /// returned JNI call) is gone.
    pub fn close_if_started(&mut self) {
        let Some(close) = self.close.take() else {
            return;
        };
        if self.shared.finish() || self.shared.touched() {
            // `AssertUnwindSafe`: the hook is `FnOnce()` best-effort cleanup and
            // the producer is being torn down regardless, so swallowing its
            // panic leaves no observable state inconsistent.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(close));
        }
    }
}

impl<C: FnOnce()> Drop for RequestSourceCloser<'_, C> {
    fn drop(&mut self) {
        // Runs on unwind when the happy-path `close_if_started()` did not.
        self.close_if_started();
    }
}

type RequestFrame = Result<Bytes, StreamAbort>;

/// Minimal `http_body::Body` implementation backed by an mpsc
/// `Receiver<Result<Bytes, StreamAbort>>` — used by
/// `dispatch_bidirectional_streaming` to feed request body chunks
/// into axum.  A producer error is forwarded as a body error so a
/// truncated upload is not seen as a clean EOF.  Generic over the host's
/// pull closure (no `Box<dyn FnMut>` per dispatch).
///
/// Also enforces [`crate::max_streaming_request_bytes`]: once the received
/// total exceeds `max_bytes` (`0` = unlimited) the body errors out with
/// [`StreamAbort`], the channel is dropped (stopping the producer), and
/// [`BidiShared::limit_exceeded`] is latched so the dispatcher can answer
/// `413` if the response header has not been committed yet.
pub struct ChannelBody<P> {
    pub(super) rx: Option<tokio::sync::mpsc::Receiver<RequestFrame>>,
    /// One-shot producer slot: `Some` until the producer is started or given
    /// up, then `None` for good. The first `poll_frame` that gets as far as
    /// the channel lazily spawns the producer task and takes the slot. An
    /// inline pull (`inline_pull.rs`) that reports `End` or `Error`, an inline
    /// chunk that trips the request cap, and `abandon()` clear it too.
    /// `Option::take` is that one-shot transition, so the lazy-start semantics
    /// (channel + producer NOT created until the handler polls the body) hold.
    pub(super) pull_chunk: Option<P>,
    /// Product-capped channel capacity (chunk_bytes * slots <= 64 MiB)
    /// so a large configured chunk size can't multiply with the channel
    /// capacity into multi-GB peak buffering. See
    /// [`effective_streaming_channel_capacity`].
    pub(super) capacity: usize,
    /// Request-body byte cap (`0` = unlimited).
    pub(super) max_bytes: usize,
    /// Body bytes delivered to the handler so far.
    pub(super) received: usize,
    /// Producer slots this body draws from: `None` = the process-wide cap,
    /// resolved only when the producer is about to start.  A test seam: tests
    /// inject a leaked semaphore of their own.
    pub(super) slots: Option<&'static Semaphore>,
    /// In-progress wait for a producer slot while the cap is saturated.
    pub(super) permit_wait: Option<PermitFuture>,
    /// Inline pulls left before the producer takes over (see
    /// `inline_pull.rs`).
    pub(super) inline_budget: u16,
    /// Rest of an inline host chunk that was larger than the streaming chunk
    /// size, split like the producer splits it (`inline_pull.rs`). Drained
    /// before the next pull; empty in every other case.
    pub(super) inline_pending: Bytes,
    /// The state shared with the dispatcher, the closer and the producer
    /// (inline gate, cap latch, clean-end flag, producer handle).
    pub(super) shared: Arc<BidiShared>,
    /// Latched by every failure (producer `Error`, a channel closed without
    /// `End`, the request cap, a refused producer start, an inline `Error`).
    /// Once set, every later poll fails too instead of reading as a clean
    /// EOF — `clean_end` cannot serve this purpose, because the producer can
    /// publish `End` while frames queued before a limit trip are still unread.
    pub(super) failed: bool,
}

impl<P> ChannelBody<P>
where
    P: FnMut() -> RequestChunk + Send + 'static,
{
    /// `inline_budget`: the inline pulls this body may take
    /// ([`crate::config::inline_pull_budget`]).
    pub fn new(
        pull_chunk: P,
        max_bytes: usize,
        inline_budget: u16,
        shared: Arc<BidiShared>,
    ) -> Self {
        Self {
            rx: None,
            pull_chunk: Some(pull_chunk),
            capacity: effective_streaming_channel_capacity(),
            max_bytes,
            received: 0,
            slots: None,
            permit_wait: None,
            inline_budget,
            inline_pending: Bytes::new(),
            shared,
            failed: false,
        }
    }

    /// Start the producer on the first poll, once a producer slot
    /// ([`max_streaming_request_producers`]) is available.  `Pending` while
    /// waiting for a slot (no thread is held meanwhile).  `Err` when the
    /// dispatch already finished (see [`RequestSourceCloser::close_if_started`]):
    /// the source is then dropped unread.
    pub(super) fn poll_start_producer(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), StreamAbort>> {
        if self.rx.is_none() && self.pull_chunk.is_some() {
            let Poll::Ready(permit) = self.poll_producer_slot(cx) else {
                // Still waiting for a slot.  A dispatch that finishes while
                // this body waits wakes it (`BidiShared::finish`), and the
                // re-check below then fails the body: it will never read the
                // source, so it must not wait for a slot that another upload
                // may hold for good.  The waker is parked before the check.
                self.shared.park_slot_waiter(cx.waker());
                if self.shared.finished() {
                    return self.abandon();
                }
                return Poll::Pending;
            };
            if let Some(pull) = self.pull_chunk.take()
                && !self.start_producer(pull, permit)
            {
                return self.abandon();
            }
        }
        Poll::Ready(Ok(()))
    }

    /// Fails the body without starting a producer: the source is dropped
    /// unread and every later poll fails too.
    fn abandon(&mut self) -> Poll<Result<(), StreamAbort>> {
        self.pull_chunk = None;
        self.permit_wait = None;
        self.failed = true;
        Poll::Ready(Err(StreamAbort))
    }

    /// Acquire one producer slot: an uncontended `try_acquire` costs no
    /// allocation; only a saturated cap boxes the waiting future.
    pub(super) fn poll_producer_slot(&mut self, cx: &mut Context<'_>) -> Poll<Option<SlotPermit>> {
        let slots: &'static Semaphore = self.slots.get_or_insert_with(producer_slots);
        if self.permit_wait.is_none()
            && let Ok(permit) = slots.try_acquire()
        {
            return Poll::Ready(Some(permit));
        }
        let wait = self
            .permit_wait
            .get_or_insert_with(|| Box::pin(slots.acquire()));
        let Poll::Ready(acquired) = wait.as_mut().poll(cx) else {
            return Poll::Pending;
        };
        self.permit_wait = None;
        // The semaphore is never closed; an `Err` ("closed") would only run
        // this producer uncapped rather than stall the upload.
        Poll::Ready(acquired.ok())
    }

    /// Spawn the producer — unless the dispatch already finished, in which
    /// case `pull` and the slot are dropped unused and `false` is returned.
    /// The check and the spawn run under the shared slot lock, so they
    /// cannot interleave with the dispatcher's finish + "was it started?"
    /// check ([`BidiShared::finish`]).
    fn start_producer(&mut self, pull: P, permit: Option<SlotPermit>) -> bool {
        let shared = Arc::clone(&self.shared);
        let mut slot = shared.lock_slot();
        if shared.finished() {
            return false;
        }
        // Bounded mpsc (see effective_streaming_channel_capacity) — gives
        // natural backpressure between the pull_chunk producer thread and the
        // axum handler consumer. The channel is created with the producer so
        // unpolled bodies avoid both pieces of setup.
        // The polling thread now waits on the producer for every chunk: a
        // host thread driving the dispatch spins briefly before it parks
        // (cleared in `poll_frame` once the channel is done).
        crate::park::set_spin_waits(true);
        let (tx, rx) = tokio::sync::mpsc::channel::<RequestFrame>(self.capacity);
        self.rx = Some(rx);
        slot.handle = Some(spawn_request_producer(
            pull,
            tx,
            permit,
            Arc::clone(&self.shared),
        ));
        true
    }
}

// The body never pins its fields (the pull closure is only ever called
// through `&mut`), so it is `Unpin` whatever the closure is.
impl<P> Unpin for ChannelBody<P> {}

impl<P> HttpBody for ChannelBody<P>
where
    P: FnMut() -> RequestChunk + Send + 'static,
{
    type Data = Bytes;
    type Error = StreamAbort;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(frame) = self.poll_inline() {
            return Poll::Ready(frame);
        }
        match self.poll_start_producer(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(abort)) => return Poll::Ready(Some(Err(abort))),
            Poll::Ready(Ok(())) => {}
        }

        let this = &mut *self;
        let frame = recv_frame(
            &mut this.rx,
            &mut this.received,
            this.max_bytes,
            &mut this.failed,
            &this.shared,
            cx,
        );
        if this.rx.is_none() {
            // The channel is done (ended, failed, over the cap): this thread
            // no longer waits on the producer.
            crate::park::set_spin_waits(false);
        }
        frame
    }
}

/// The channel half of [`ChannelBody::poll_frame`], independent of the pull
/// closure type (not monomorphised per closure).
fn recv_frame(
    rx: &mut Option<tokio::sync::mpsc::Receiver<RequestFrame>>,
    received: &mut usize,
    max_bytes: usize,
    failed: &mut bool,
    shared: &BidiShared,
    cx: &mut Context<'_>,
) -> Poll<Option<Result<Frame<Bytes>, StreamAbort>>> {
    let Some(channel) = rx.as_mut() else {
        // No channel left: a failed body keeps failing; a cleanly ended
        // one is EOF.
        return if *failed {
            Poll::Ready(Some(Err(StreamAbort)))
        } else {
            Poll::Ready(None)
        };
    };
    match channel.poll_recv(cx) {
        Poll::Ready(Some(Ok(bytes))) => {
            *received = received.saturating_add(bytes.len());
            if max_bytes != 0 && *received > max_bytes {
                // Over the streaming request cap: latch the flag, drop the
                // receiver (the producer's next send fails → it stops
                // pulling) and fail the body instead of truncating it.
                shared.limit_exceeded.store(true, Ordering::Release);
                *failed = true;
                *rx = None;
                return Poll::Ready(Some(Err(StreamAbort)));
            }
            Poll::Ready(Some(Ok(Frame::data(bytes))))
        }
        // Producer reported an abort: surface it as a body error so
        // axum/the handler rejects the truncated upload.
        Poll::Ready(Some(Err(abort))) => {
            *rx = None;
            *failed = true;
            Poll::Ready(Some(Err(abort)))
        }
        // The channel closed.  Only a producer that saw the host's
        // explicit `End` marks the body complete; any other close (the
        // `spawn_blocking` task dropped unrun during runtime shutdown, a
        // producer torn down mid-stream) must not be mistaken for a clean
        // EOF — that would accept a truncated upload as complete.
        Poll::Ready(None) => {
            *rx = None;
            if shared.clean_end.load(Ordering::Acquire) {
                Poll::Ready(None)
            } else {
                *failed = true;
                Poll::Ready(Some(Err(StreamAbort)))
            }
        }
        Poll::Pending => Poll::Pending,
    }
}

/// The producer thread's wake-up: its [`Parker`] (registered in the shared
/// state, so [`BidiShared::finish`] can wake it) and a [`Waker`] over it for
/// the channel.  Built ONCE per producer, on the producer thread.
pub(super) struct ProducerWake {
    parker: Arc<Parker>,
    waker: Waker,
}

impl ProducerWake {
    /// A wake-up for the current thread, registered with `shared`.
    pub(super) fn register(shared: &BidiShared) -> Self {
        let parker = Arc::new(Parker::new());
        shared.register_producer(&parker);
        let waker = Waker::from(Arc::clone(&parker));
        Self { parker, waker }
    }
}

/// Queue `frame` for the request body, waiting while the channel is full —
/// but only until the dispatch finished ([`BidiShared::finish`]).  `false`
/// = stop producing: the receiver is gone, or the dispatch finished while
/// the channel was full.  The second case is a body that outlived the
/// dispatch (moved into a detached task) and is no longer polled: a plain
/// `blocking_send` would park this thread forever, holding the blocking
/// thread, the producer slot and the host pull closure, and make every such
/// dispatch wait out [`REQUEST_PRODUCER_JOIN_GRACE`].
///
/// A wait costs no allocation and no lock beyond the channel's own: the
/// per-producer waker is reused, and `finish` wakes the registered parker
/// (see the protocol in `streaming/shared.rs`).
pub(super) fn send_frame(
    tx: &tokio::sync::mpsc::Sender<RequestFrame>,
    frame: RequestFrame,
    shared: &BidiShared,
    wake: &ProducerWake,
) -> bool {
    let frame = match tx.try_send(frame) {
        Ok(()) => return true,
        Err(TrySendError::Closed(_)) => return false,
        Err(TrySendError::Full(frame)) => frame,
    };
    let mut reserve = pin!(tx.reserve());
    let mut cx = Context::from_waker(&wake.waker);
    // `None`: the dispatch finished first; `Some(Err(_))`: the receiver is
    // gone.
    let reserved =
        shared.wait_unless_finished(&wake.parker, || match reserve.as_mut().poll(&mut cx) {
            Poll::Ready(reserved) => Some(reserved),
            Poll::Pending => None,
        });
    let Some(Ok(slot)) = reserved else {
        return false;
    };
    slot.send(frame);
    true
}

fn spawn_request_producer<P>(
    mut pull: P,
    tx: tokio::sync::mpsc::Sender<RequestFrame>,
    permit: Option<SlotPermit>,
    shared: Arc<BidiShared>,
) -> tokio::task::JoinHandle<()>
where
    P: FnMut() -> RequestChunk + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        // Producer slot: released when this blocking task ends — or when the
        // runtime drops it unrun at shutdown.
        let _permit = permit;
        // Registered once, before the first `finished` check below (see the
        // finish protocol in `streaming/shared.rs`).
        let wake = ProducerWake::register(&shared);
        // Fallback sender for the OUTER panic guard: if any panic escapes
        // the producer loop below (not just `pull()`, but `Bytes::from`, the
        // chunk-splitter `while`, or `send_frame`), the catch below
        // surfaces it as `StreamAbort` so axum sees an errored body — the
        // same "no silent truncation" discipline the prior per-pull catch
        // enforced, now extended to the whole loop body.  `mpsc::Sender`'s
        // `Clone` is a single `Arc` bump paid ONCE per producer spawn (not
        // per chunk); the outer `tx` still moves into the closure below so
        // the happy path uses exactly one sender.
        let tx_fallback = tx.clone();
        // Borrowed by the loop: every send gives up once the dispatch
        // finished, see `send_frame`.
        let state: &BidiShared = &shared;
        let wake_ref = &wake;
        // ONE outer `catch_unwind` (installed once per producer spawn, not
        // per chunk): a panic ANYWHERE in the loop body — `pull()`,
        // `Bytes::from`, the chunk splitter, `send_frame`, the empty-pull
        // back-off — surfaces as `StreamAbort` below, so a truncated upload is
        // never accepted as a complete request body (a panic unwinding out of
        // the `spawn_blocking` task would otherwise be a silently discarded
        // `JoinError` and a clean end-of-stream).
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            // `End` ends the stream; an empty `Data(_)` is skipped (it's not
            // EOF); `Error` forwards a `StreamAbort` so the body errors out
            // instead of ending cleanly.  A failed `send_frame` means the
            // receiver — axum's request body — was dropped because the
            // handler aborted mid-stream, or the dispatch finished while the
            // channel was full and nobody polls the body: stop pulling.
            let mut empty = EmptyPullBackoff::new(MAX_EMPTY_WAIT);
            // Read once: the configured max bytes per queued frame. A host
            // `pull()` may return an arbitrarily large `Vec`; splitting it into
            // `<= max_chunk` pieces below keeps the channel's `slots * chunk_bytes`
            // memory bound REAL instead of `slots * arbitrary`.
            let max_chunk = crate::config::streaming_chunk_bytes();
            // A body that outlived the dispatch never reads the host source
            // again (its caller frame may be gone).
            while !state.finished() {
                let next = pull();
                if forward_chunk(next, &tx, state, wake_ref, &mut empty, max_chunk).is_break() {
                    break;
                }
            }
        }));
        // Any panic that escaped the loop above surfaces here as a
        // `StreamAbort` on the pre-cloned fallback sender — best-effort,
        // a no-op if the receiver is already gone.
        if outcome.is_err() {
            let _ = send_frame(&tx_fallback, Err(StreamAbort), &shared, &wake);
        }
        // tx / tx_fallback dropped at end of scope → axum sees end-of-stream
        // (or the forwarded error above).
    })
}

/// Forward one host pull result into the request channel; `Break` = stop
/// producing.  Independent of the pull closure type (not monomorphised per
/// closure).
fn forward_chunk(
    next: RequestChunk,
    tx: &tokio::sync::mpsc::Sender<RequestFrame>,
    state: &BidiShared,
    wake: &ProducerWake,
    empty: &mut EmptyPullBackoff,
    max_chunk: usize,
) -> std::ops::ControlFlow<()> {
    use std::ops::ControlFlow::{Break, Continue};
    match next {
        RequestChunk::Data(chunk) => {
            if chunk.is_empty() {
                // Empty means "nothing right now, keep open": the back-off
                // yields for a short spin, then sleeps with a growing delay so
                // a slow source does not peg a blocking-pool core. Only a
                // source silent for the whole `MAX_EMPTY_WAIT` budget (a stuck
                // or hostile producer) is aborted with a `StreamAbort`.
                if empty.on_empty() {
                    return Continue(());
                }
                let _ = send_frame(tx, Err(StreamAbort), state, wake);
                return Break(());
            }
            empty.on_data();
            // Enforce the per-frame size cap: split an oversized host chunk
            // into `<= max_chunk` pieces (`split_to` is an O(1) refcount
            // slice, no copy); a conformant chunk sends in a single iteration.
            let mut bytes = Bytes::from(chunk);
            while !bytes.is_empty() {
                let piece = if bytes.len() > max_chunk {
                    bytes.split_to(max_chunk)
                } else {
                    std::mem::take(&mut bytes)
                };
                // Receiver gone (the dispatch finished or the handler
                // abandoned the request): stop producing.
                if !send_frame(tx, Ok(piece), state, wake) {
                    return Break(());
                }
            }
            Continue(())
        }
        RequestChunk::End => {
            // Published BEFORE `tx` drops, so the receiver sees the flag once
            // it observes the closed channel.
            state.clean_end.store(true, Ordering::Release);
            Break(())
        }
        RequestChunk::Error => {
            // Best-effort: if the receiver is already gone there is nothing
            // to abort.
            let _ = send_frame(tx, Err(StreamAbort), state, wake);
            Break(())
        }
    }
}

/// Join the request producer (if it was started), waiting at most
/// [`REQUEST_PRODUCER_JOIN_GRACE`]; a producer still running after the
/// grace is detached (see the constant's docs).  Called only AFTER the
/// request source was closed, so the wait is normally instantaneous.
pub async fn join_request_producer(shared: &BidiShared) {
    // Take the handle and release the guard on the same statement: a
    // `MutexGuard` is not `Send` and must never be held across the `.await`.
    let handle = shared.lock_slot().handle.take();
    let Some(handle) = handle else {
        return;
    };
    // Fast path: an already-finished producer is joined without arming a
    // timer (so the common case needs no Tokio time driver).  A producer
    // that is not finished yet is usually only instructions away from it —
    // it published `End` (which is what let the handler return) or its send
    // just failed, and all that is left is returning from the blocking task —
    // so the join watches for a few spin hints before it pays for a timer
    // registration and a park that the exit would interrupt at once.  (The
    // window is real once the host thread spins for its chunks and sees the
    // channel close without a wake-up latency: `hostpath` 1 MiB upload, some
    // 400–580 of about 350 000 joins armed the timer without the spin, 0–44
    // with it.)
    let mut spins = PRODUCER_EXIT_SPINS;
    while !handle.is_finished() {
        if spins == 0 {
            // Slow path: bounded wait. On elapse the `JoinHandle` is dropped,
            // which DETACHES (does not cancel) the blocking task — it owns
            // everything it touches and exits on its own once its read
            // returns.
            let _ = tokio::time::timeout(REQUEST_PRODUCER_JOIN_GRACE, handle).await;
            return;
        }
        spins -= 1;
        std::hint::spin_loop();
    }
    let _ = handle.await;
}
