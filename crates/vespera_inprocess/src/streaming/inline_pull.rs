//! Inline request-body pulls: the small-body fast path of the
//! bidirectional streaming request [`ChannelBody`].
//!
//! Starting the request producer costs a producer slot, a bounded `mpsc`
//! channel, a `spawn_blocking` hand-off to another thread (where the JNI
//! pull closure must also resolve its `JNIEnv`) and a cross-thread wake
//! per chunk.  For a small body — one chunk followed by `End` — that fixed
//! setup dominates the whole dispatch.
//!
//! When the dispatch future is driven **directly by a multi-thread
//! `Runtime::block_on`** (no Tokio task id — the JNI symbols and other blocking FFI callers), the
//! calling thread is already a thread that may block, so the first
//! [`INLINE_PULL_BUDGET`] pulls run right there inside `poll_frame`.  A
//! body that ends within the budget never starts the producer at all; a
//! longer one falls back to the spawned producer for the rest, which keeps
//! pulling from the same closure (no chunk is lost or reordered).
//!
//! Inline pulls are only taken while they cannot change observable
//! behaviour beyond latency:
//! - **before the handler returned its response** ([`InlineState`], cleared
//!   by the dispatcher): a body polled while the response streams may be
//!   an interactive protocol whose client waits for response bytes (and the
//!   "flush before waiting" hint) before sending more — such a read must
//!   never block the thread that delivers the response;
//! - **without a [`crate::dispatch_timeout`]**: a blocking inline read
//!   cannot be pre-empted by the deadline, whereas a parked producer is
//!   unblocked by the request-source close that follows a `504`;
//! - **outside a spawned task**: a pull must never block a runtime worker;
//! - **on a multi-thread runtime** only: a current-thread runtime's
//!   `block_on` thread is its only worker, so a pull waiting on one of its
//!   tasks would hang.  The pull runs under `tokio::task::block_in_place`
//!   (the thread gives up its worker role and exits the runtime's entered
//!   state, which lets Tokio's blocking APIs behave as on the
//!   `spawn_blocking` producer thread, but keeps the handle, so
//!   `Handle::current()` still works).
//!
//! **Caveat — handler-side timeouts.** An inline pull blocks the polling
//! thread *inside* `poll_frame`, so a timeout the handler itself puts around
//! a body read (`tokio::time::timeout(d, body.frame())`, a `select!` against
//! a `sleep`) cannot fire while that read blocks: the timer is only looked at
//! after the poll returns, i.e. once the host source delivered a chunk, `End`
//! or an error.  This affects at most the first [`INLINE_PULL_BUDGET`] reads
//! of a request.  A handler that must bound those reads with its own timer
//! should either read the body inside a spawned task (a task id disables the
//! fast path, the producer then blocks a `spawn_blocking` thread instead) or
//! rely on [`crate::dispatch_timeout`], which disables the fast path for the
//! whole process.
//!
//! Backpressure is trivially preserved (a pull happens only when the
//! handler asks for a frame), the [`crate::max_streaming_request_bytes`]
//! cap is enforced on the same running total, an inline chunk larger than
//! [`crate::streaming_chunk_bytes`] is delivered in pieces of that size (the
//! producer's per-frame bound, the rest kept in `inline_pending`), and a pull that reports
//! [`RequestChunk::Error`] — or panics — fails the body with
//! [`StreamAbort`] exactly like the producer would.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Waker;

use bytes::Bytes;
use http_body::Frame;
use tokio::sync::Notify;
use tokio::sync::futures::Notified;

use super::producer::ChannelBody;
use super::{RequestChunk, StreamAbort};

/// Inline pulls allowed per request body: the first chunk plus the probe
/// that observes `End` for a one-chunk body.  Further pulls go through the
/// spawned producer.
pub(super) const INLINE_PULL_BUDGET: u8 = 2;

/// One inline poll result: `None` = fall back to the producer.
type InlineFrame = Option<Option<Result<Frame<Bytes>, StreamAbort>>>;

impl ChannelBody {
    /// Whether the next frame may be pulled on the polling thread.
    fn inline_pull_allowed(&self) -> bool {
        self.inline_budget > 0
            && self.rx.is_none()
            && self.pull_chunk.is_some()
            && self.inline.open.load(Ordering::Acquire)
            && tokio::task::try_id().is_none()
            && on_multi_thread_runtime()
    }

    /// Pull the next frame inline when allowed (see the module docs).
    /// Returns `None` when the producer must take over; otherwise the
    /// frame for `poll_frame` to return.
    pub(super) fn poll_inline(&mut self) -> InlineFrame {
        // The rest of an oversized inline chunk goes out first: the host is
        // not pulled again until every split piece was delivered.
        if !self.inline_pending.is_empty() {
            return Some(Some(Ok(Frame::data(split_piece(&mut self.inline_pending)))));
        }
        while self.inline_pull_allowed() {
            self.inline_budget -= 1;
            self.inline.touched.store(true, Ordering::Release);
            let pull = self.pull_chunk.as_mut()?;
            // Same discipline as the producer's outer `catch_unwind`: a
            // panicking pull aborts the body instead of unwinding into the
            // handler (or across the FFI boundary of the caller).
            //
            // `block_in_place` exits the runtime's entered state for the pull
            // (on the non-worker `block_on` thread it moves no core, only
            // clears the entered flag; the handle stays, so `Handle::current()`
            // works inside the pull): a pull may use Tokio's blocking APIs
            // (`blocking_recv`, `blocking_lock`, `Handle::block_on`) exactly
            // as on the `spawn_blocking` producer thread, where they are
            // allowed, instead of panicking into a body error.
            let chunk = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tokio::task::block_in_place(pull)
            }))
            .unwrap_or(RequestChunk::Error);
            match chunk {
                // "Nothing right now, keep open": spend budget, retry.
                RequestChunk::Data(data) if data.is_empty() => {}
                RequestChunk::Data(data) => return Some(Some(self.inline_data(data))),
                RequestChunk::End => {
                    self.pull_chunk = None;
                    return Some(None);
                }
                RequestChunk::Error => {
                    self.pull_chunk = None;
                    self.failed = true;
                    return Some(Some(Err(StreamAbort)));
                }
            }
        }
        None
    }

    /// Account an inline chunk against the streaming request cap.
    fn inline_data(&mut self, data: Vec<u8>) -> Result<Frame<Bytes>, StreamAbort> {
        self.received = self.received.saturating_add(data.len());
        if self.max_bytes != 0 && self.received > self.max_bytes {
            // Over the cap: latch the flag and drop the source closure
            // (nothing more is pulled), failing the body like the
            // channel path does.
            self.limit_exceeded.store(true, Ordering::Release);
            self.pull_chunk = None;
            self.failed = true;
            return Err(StreamAbort);
        }
        // Same per-frame bound as the producer: an oversized host chunk is
        // split, the remainder waits in `inline_pending`.
        let mut bytes = Bytes::from(data);
        let piece = split_piece(&mut bytes);
        self.inline_pending = bytes;
        Ok(Frame::data(piece))
    }
}

/// Take the next frame of an inline chunk: at most `streaming_chunk_bytes`
/// bytes, the bound the producer enforces on every queued frame. `split_to`
/// and `mem::take` move `Bytes` handles only, so no bytes are copied.
fn split_piece(bytes: &mut Bytes) -> Bytes {
    let max_chunk = crate::config::streaming_chunk_bytes();
    if bytes.len() > max_chunk {
        bytes.split_to(max_chunk)
    } else {
        std::mem::take(bytes)
    }
}

/// Whether the polling thread drives a **multi-thread** runtime's
/// `block_on`.  On a current-thread runtime the `block_on` thread is the
/// runtime's only worker: an inline read that waits on a task of that same
/// runtime (a `std::sync::mpsc` sender fed by a spawned task) would never be
/// woken, and `block_in_place` is unavailable there.  The producer thread
/// takes every pull instead.
fn on_multi_thread_runtime() -> bool {
    tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
}

/// Inline-pull state shared between a request [`ChannelBody`], the
/// dispatcher and the request-source closer.
#[derive(Debug)]
pub(super) struct InlineState {
    /// Inline pulls are allowed only while set: cleared once the handler
    /// returned its response, never set when a dispatch timeout is armed.
    open: AtomicBool,
    /// The request source was pulled inline at least once.
    touched: AtomicBool,
    /// The dispatch finished (set by the request-source closer under the
    /// producer-handle lock): a body that outlived it never reads again.
    finished: AtomicBool,
    /// Woken by [`InlineState::finish`]: a started producer waiting for
    /// channel space gives up instead of blocking forever on a body that
    /// outlived the dispatch and is no longer polled.
    finished_notify: Notify,
    /// Waker of a body parked waiting for a producer slot: [`finish`] wakes
    /// it, so the body re-polls, sees the finish and fails instead of waiting
    /// for a slot that another upload may hold for good.
    slot_waiter: Mutex<Option<Waker>>,
}

impl InlineState {
    pub(super) fn new(open: bool) -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(open),
            touched: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            finished_notify: Notify::new(),
            slot_waiter: Mutex::new(None),
        })
    }

    /// The dispatch returned (or is unwinding): no further source reads,
    /// inline or through a producer.
    pub(super) fn finish(&self) {
        self.open.store(false, Ordering::Release);
        self.finished.store(true, Ordering::Release);
        self.finished_notify.notify_waiters();
        // Take the waker in its own statement: an `if let` scrutinee's guard
        // would live through the body, so `wake()` would run under the lock.
        let waiter = self.lock_slot_waiter().take();
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    /// Remembers `waker` as the parked slot waiter.  The caller stores it
    /// before re-checking [`InlineState::finished`], so a finish racing the
    /// check either sees the waker (and wakes it) or is seen by the check.
    pub(super) fn park_slot_waiter(&self, waker: &Waker) {
        *self.lock_slot_waiter() = Some(waker.clone());
    }

    fn lock_slot_waiter(&self) -> MutexGuard<'_, Option<Waker>> {
        self.slot_waiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Resolves once [`InlineState::finish`] notifies.  Callers `enable` it
    /// and only then re-check [`InlineState::finished`], so a finish racing
    /// the check is never missed.
    pub(super) fn finished_notified(&self) -> Notified<'_> {
        self.finished_notify.notified()
    }

    /// Whether [`InlineState::finish`] ran.
    pub(super) fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// The handler returned: no further inline pulls.
    pub(super) fn close(&self) {
        self.open.store(false, Ordering::Release);
    }

    /// Whether the request source was pulled inline — the closer then
    /// closes it after the response like a started producer's source.
    pub(super) fn touched(&self) -> bool {
        self.touched.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, task::Wake, time::Duration};

    use super::*;

    /// A waker that re-enters the slot-waiter lock when woken, the way a
    /// task re-parking itself from inside its own wake would.
    struct ReparkOnWake(Arc<InlineState>);

    impl Wake for ReparkOnWake {
        fn wake(self: Arc<Self>) {
            self.0.park_slot_waiter(Waker::noop());
        }
    }

    #[test]
    fn finish_wakes_the_parked_waiter_outside_the_slot_waiter_lock() {
        let state = InlineState::new(true);
        state.park_slot_waiter(&Waker::from(Arc::new(ReparkOnWake(Arc::clone(&state)))));
        // Without the fix `finish` wakes under the slot-waiter lock, so the
        // re-park deadlocks; the worker thread then never reports back.
        let (done_tx, done_rx) = mpsc::channel();
        let worker = Arc::clone(&state);
        std::thread::spawn(move || {
            worker.finish();
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("finish must not deadlock when the waker re-parks");
        assert!(state.finished());
    }
}
