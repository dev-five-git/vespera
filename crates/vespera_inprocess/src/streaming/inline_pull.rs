//! Inline request-body pulls: the small-body fast path of the
//! bidirectional streaming request [`ChannelBody`].
//!
//! Starting the request producer costs a producer slot, a bounded `mpsc`
//! channel, a `spawn_blocking` hand-off to another thread (where the JNI
//! pull closure must also resolve its `JNIEnv`) and a cross-thread wake
//! per chunk.  For a small body — one chunk followed by `End` — that fixed
//! setup dominates the whole dispatch.
//!
//! When the dispatch future is driven **directly on a thread that may block**
//! — a multi-thread `Runtime::block_on`, or the shared runtime's
//! `RuntimeLease::block_on` (no Tokio task id — the JNI symbols and other
//! blocking FFI callers) — the first pulls run right there inside
//! `poll_frame`, up to the body's **inline budget**.  A body that ends within
//! the budget never starts the producer at all; a longer one falls back to
//! the spawned producer for the rest, which keeps pulling from the same
//! closure (no chunk is lost or reordered).
//!
//! The budget ([`crate::config::inline_pull_budget`]) is 3 by default — the
//! first chunk, the probe that observes `End` for a one-chunk body, and one
//! more so a body of two chunks (up to twice [`crate::streaming_chunk_bytes`],
//! 512 KiB by default) also ends inline instead of starting the whole
//! producer only to observe its `End`.  With a raised
//! [`crate::streaming_inline_pulls`] cap, a body that declares its
//! `Content-Length` gets one pull per chunk plus the `End` probe (up to the
//! cap), so it is read inline whole; `0` turns the fast path off.
//!
//! Inline pulls are only taken while they cannot change observable
//! behaviour beyond latency:
//! - **before the handler returned its response** ([`BidiShared::open`],
//!   cleared by the dispatcher): a body polled while the response streams may be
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
//!   (inside a `Runtime::block_on` the thread exits the runtime's entered
//!   state for it; under `RuntimeLease::block_on` it never entered one), so
//!   Tokio's blocking APIs behave as on the `spawn_blocking` producer thread
//!   while the handle stays, so `Handle::current()` still works.
//!
//! **Caveat — handler-side timeouts.** An inline pull blocks the polling
//! thread *inside* `poll_frame`, so a timeout the handler itself puts around
//! a body read (`tokio::time::timeout(d, body.frame())`, a `select!` against
//! a `sleep`) cannot fire while that read blocks: the timer is only looked at
//! after the poll returns, i.e. once the host source delivered a chunk, `End`
//! or an error.  This affects at most the reads inside the inline budget: the
//! first three of a request by default, and every read of a body that
//! declares its length once [`crate::streaming_inline_pulls`] is raised far
//! enough to cover it (which is why that cap is opt-in).  A handler that must
//! bound those reads with its own timer should either read the body inside a
//! spawned task (a task id disables the fast path, the producer then blocks a
//! `spawn_blocking` thread instead), set [`crate::streaming_inline_pulls`] to
//! `0`, or rely on [`crate::dispatch_timeout`], which disables the fast path
//! for the whole process.
//!
//! Backpressure is trivially preserved (a pull happens only when the
//! handler asks for a frame), the [`crate::max_streaming_request_bytes`]
//! cap is enforced on the same running total, an inline chunk larger than
//! [`crate::streaming_chunk_bytes`] is delivered in pieces of that size (the
//! producer's per-frame bound, the rest kept in `inline_pending`), and a pull that reports
//! [`RequestChunk::Error`] — or panics — fails the body with
//! [`StreamAbort`] exactly like the producer would.

use std::sync::atomic::Ordering;

use bytes::Bytes;
use http_body::Frame;

use super::producer::ChannelBody;
#[cfg(doc)]
use super::shared::BidiShared;
use super::{RequestChunk, StreamAbort};

/// One inline poll result: `None` = fall back to the producer.
type InlineFrame = Option<Option<Result<Frame<Bytes>, StreamAbort>>>;

impl<P> ChannelBody<P>
where
    P: FnMut() -> RequestChunk + Send + 'static,
{
    /// Whether the next frame may be pulled on the polling thread.
    fn inline_pull_allowed(&self) -> bool {
        self.inline_budget > 0
            && self.rx.is_none()
            && self.pull_chunk.is_some()
            && self.shared.open.load(Ordering::Acquire)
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
            self.shared.touched.store(true, Ordering::Release);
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
            self.shared.limit_exceeded.store(true, Ordering::Release);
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
