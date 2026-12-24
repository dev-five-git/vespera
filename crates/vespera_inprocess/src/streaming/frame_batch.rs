//! The header-first streaming body tail and its ready-frame coalescing.

use std::ops::ControlFlow;
use std::pin::Pin;
use std::task::Poll;

use axum::body::Body;
use bytes::Bytes;
use http_body::Body as _;

use super::StreamOutcome;

/// Post-header body tail shared by every header-first streaming path and
/// [`crate::PendingDirectResponse::stream`]: frame-by-frame delivery with
/// ready-frame coalescing and (with `flush_hints`) an empty-chunk flush hint
/// before the body waits.  The header was just delivered, so it starts
/// "unflushed".
///
/// Frames that are already available are coalesced into one sink call (fewer
/// FFI crossings for bodies made of many small frames), and only when the body
/// actually waits is the batch delivered — followed by a flush hint on the
/// header-first paths, so a latency-sensitive stream (SSE, chunked progress)
/// reaches the client now instead of sitting in the host's output buffer.  A
/// body that never waits (an in-memory payload) is never flushed early, so bulk
/// throughput is unchanged.  All of it happens inside the poll that found the
/// body waiting, whose waker the body has: it is polled once per wake-up.
pub async fn stream_body_tail<F>(
    mut body: Body,
    on_chunk: &mut F,
    flush_hints: bool,
) -> StreamOutcome
where
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    let mut batch = FrameBatch::new(crate::config::streaming_chunk_bytes());
    // Something (the header, then body bytes) reached the sink since the
    // last flush hint.
    let mut unflushed = flush_hints;
    std::future::poll_fn(move |cx| {
        while let Poll::Ready(next) = Pin::new(&mut body).poll_frame(cx) {
            let Some(Ok(frame)) = next else {
                // The end — or the response body aborted mid-stream after the
                // header was committed: status/headers can no longer change, so
                // deliver what was already produced and surface the truncation
                // so the host can abort the transport instead of sending a
                // clean terminator over a short body.
                if batch.deliver(on_chunk).is_break() {
                    return Poll::Ready(StreamOutcome::SinkStopped);
                }
                return Poll::Ready(if next.is_none() {
                    StreamOutcome::Complete
                } else {
                    StreamOutcome::BodyError
                });
            };
            // A non-data frame (trailers) maps to an empty chunk: skipped.
            let data = frame.into_data().unwrap_or_default();
            if data.is_empty() {
                continue;
            }
            unflushed = flush_hints;
            // The chunk sink asked to stop (e.g. the host's output sink
            // failed).  The header is already committed, so report the
            // truncation to the caller.
            if batch.push(data, on_chunk).is_break() {
                return Poll::Ready(StreamOutcome::SinkStopped);
            }
        }
        // The body waits.
        if batch.deliver(on_chunk).is_break() {
            return Poll::Ready(StreamOutcome::SinkStopped);
        }
        batch.idle();
        if std::mem::take(&mut unflushed) && on_chunk(&[]).is_break() {
            return Poll::Ready(StreamOutcome::SinkStopped);
        }
        Poll::Pending
    })
    .await
}

/// Coalesces response frames that are ready back-to-back into one sink call.
///
/// The first frame is held zero-copy (a single-frame body — the common
/// `Json` / `Bytes` response — is delivered without any copy); only a
/// second small frame arriving before the body waits starts a copying
/// batch, capped at the streaming chunk size so the buffered amount stays
/// `O(chunk)`.
///
/// Only frames below [`MERGE_MAX`] are merged: coalescing pays for itself
/// by saving sink calls on many small frames (SSE ticks, chunked JSON),
/// while a large frame is already worth one sink call on its own, and
/// copying it would only add a full memcpy of the body.  A large frame is
/// therefore held (and delivered) as-is, with whatever was batched before
/// it delivered first, so ordering is unchanged.
///
/// Retained memory: the merge buffer keeps its capacity between batches
/// (refilled by the next burst without reallocating) but is released when
/// the body goes idle ([`FrameBatch::idle`]) with more than
/// [`RETAIN_MAX`] reserved, so a long-lived stream (SSE) does not hold one
/// burst's chunk-sized buffer (256 KiB by default, up to 8 MiB) for its
/// whole life.
pub(super) struct FrameBatch {
    held: Option<Bytes>,
    merged: Vec<u8>,
    cap: usize,
}

/// Frames at least this large are never copied into a merged batch.
///
/// `cargo bench -p vespera_inprocess --bench extreme -- stream_frames`
/// (16 MiB of ready frames into a sink that copies each chunk out) puts the
/// merge copy at ~185 ns per 16 KiB frame (16 KiB frames: ~290 µs merged vs
/// ~96 µs passed through; 64 KiB: ~310 µs vs ~170 µs).  That bench sink has
/// no per-call cost, so it favours any threshold; a real sink (a JNI
/// `OutputStream.write` upcall into a servlet stream) pays a fixed cost per
/// call that merging saves, which is why frames below 16 KiB still merge.
pub(super) const MERGE_MAX: usize = 16 * 1024;

/// Merge-buffer capacity kept across an idle wait; more is released.
pub(super) const RETAIN_MAX: usize = 64 * 1024;

impl FrameBatch {
    pub(super) const fn new(cap: usize) -> Self {
        Self {
            held: None,
            merged: Vec::new(),
            cap,
        }
    }

    fn len(&self) -> usize {
        self.held.as_ref().map_or(self.merged.len(), Bytes::len)
    }

    /// Add one non-empty frame, delivering the current batch first when the
    /// frame would push it past the cap, or when either the frame or the
    /// single held frame is too large to be worth merging.
    pub(super) fn push<F>(&mut self, data: Bytes, on_chunk: &mut F) -> ControlFlow<()>
    where
        F: FnMut(&[u8]) -> ControlFlow<()>,
    {
        let held_large = self.held.as_ref().is_some_and(|h| h.len() >= MERGE_MAX);
        if data.len() >= MERGE_MAX || held_large || self.len().saturating_add(data.len()) > self.cap
        {
            self.deliver(on_chunk)?;
        }
        if self.len() == 0 {
            self.held = Some(data);
        } else {
            if let Some(held) = self.held.take() {
                // A merge starts: reserve room for a few more small frames at
                // once (both frames are below `MERGE_MAX`, and the batch never
                // exceeds `cap`) instead of doubling up from two frames.
                self.merged
                    .reserve(MERGE_MAX.min(self.cap).max(held.len() + data.len()));
                self.merged.extend_from_slice(&held);
            }
            self.merged.extend_from_slice(&data);
        }
        ControlFlow::Continue(())
    }

    /// Hand the batched bytes (if any) to the sink.
    pub(super) fn deliver<F>(&mut self, on_chunk: &mut F) -> ControlFlow<()>
    where
        F: FnMut(&[u8]) -> ControlFlow<()>,
    {
        if let Some(held) = self.held.take() {
            return on_chunk(&held);
        }
        if self.merged.is_empty() {
            return ControlFlow::Continue(());
        }
        let flow = on_chunk(&self.merged);
        self.merged.clear();
        flow
    }

    /// The body is about to wait (the batch was just delivered): release a
    /// merge buffer above [`RETAIN_MAX`] instead of holding it while idle.
    pub(super) fn idle(&mut self) {
        if self.merged.capacity() > RETAIN_MAX {
            self.merged = Vec::new();
        }
    }

    /// Reserved merge-buffer bytes (tests).
    #[cfg(test)]
    pub(super) fn retained(&self) -> usize {
        self.merged.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink() -> impl FnMut(&[u8]) -> ControlFlow<()> {
        |_| ControlFlow::Continue(())
    }

    /// The first merge reserves `MERGE_MAX` (capped at the batch cap) at
    /// once; a burst grown past `RETAIN_MAX` is released when the body goes
    /// idle, a smaller buffer is kept for the next burst.
    #[test]
    fn merge_buffer_is_reserved_once_and_released_when_idle() {
        let mut batch = FrameBatch::new(1024 * 1024);
        let mut on_chunk = sink();
        let frame = Bytes::from(vec![b'x'; 1024]);
        let _ = batch.push(frame.clone(), &mut on_chunk);
        assert_eq!(batch.retained(), 0, "one frame is held, not copied");
        let _ = batch.push(frame.clone(), &mut on_chunk);
        assert_eq!(batch.retained(), MERGE_MAX, "first merge reserves at once");
        let _ = batch.deliver(&mut on_chunk);
        batch.idle();
        assert_eq!(batch.retained(), MERGE_MAX, "a small buffer is kept");

        for _ in 0..200 {
            let _ = batch.push(frame.clone(), &mut on_chunk);
        }
        assert!(batch.retained() > RETAIN_MAX);
        let _ = batch.deliver(&mut on_chunk);
        batch.idle();
        assert_eq!(batch.retained(), 0, "a burst-sized buffer is released");
    }

    /// A batch cap below `MERGE_MAX` bounds the first reservation.
    #[test]
    fn first_merge_reservation_is_capped_by_the_batch_cap() {
        let mut batch = FrameBatch::new(4096);
        let mut on_chunk = sink();
        let _ = batch.push(Bytes::from_static(b"ab"), &mut on_chunk);
        let _ = batch.push(Bytes::from_static(b"cd"), &mut on_chunk);
        assert_eq!(batch.retained(), 4096);
    }
}
