//! Ready-frame coalescing for the header-first streaming body tail.

use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::task::Poll;

use axum::body::Body;
use bytes::Bytes;
use http_body::Body as _;

/// Poll `body` for its next frame exactly once, without waiting: `Pending`
/// means the body has nothing ready right now (its waker is registered, so a
/// following `body.frame().await` resumes normally).
pub(super) fn poll_frame_now(
    body: &mut Body,
) -> impl Future<Output = Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>>> + '_ {
    std::future::poll_fn(move |cx| Poll::Ready(Pin::new(&mut *body).poll_frame(cx)))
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
}
