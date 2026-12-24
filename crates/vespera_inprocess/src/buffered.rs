//! The buffered tail: a whole response in memory, for a caller that gets it
//! once it is complete.

use std::future::Future;

use axum::body::Body;
use bytes::Bytes;
use http_body::Body as HttpBody;
use http_body_util::BodyExt;

use crate::bounded::{
    Prefetched422, exact_len, exceeds_cap, prefetch_422_body, response_alloc_failed_wire,
    response_too_large_wire,
};
use crate::config::max_buffered_response_bytes;
use crate::envelope::ResponseMetadata;
use crate::internal::BODY_STREAM_ERROR_MSG;
use crate::wire::{error_wire, to_wire_bytes, with_wire_header};

/// A complete wire response in memory.
pub enum WireResponse {
    /// `[u32 BE header_len | JSON header | body]`.
    Whole(Vec<u8>),
    /// `[u32 BE header_len | JSON header]`, and the body as the handler made
    /// it.  A host that copies the response into memory of its own (a Java
    /// `byte[]`) copies such a body once instead of twice.  Boxed: a small
    /// response is moved as often as this.
    Apart(Box<(Vec<u8>, Bytes)>),
}

impl From<Vec<u8>> for WireResponse {
    fn from(wire: Vec<u8>) -> Self {
        Self::Whole(wire)
    }
}

impl WireResponse {
    /// The two pieces the wire response is one behind the other; the second one
    /// is empty when it is in one piece.
    #[must_use]
    pub fn pieces(&self) -> [&[u8]; 2] {
        match self {
            Self::Whole(wire) => [wire, &[]],
            Self::Apart(pieces) => [&pieces.0, &pieces.1],
        }
    }

    /// The wire response in one piece.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Whole(wire) => wire,
            Self::Apart(_) => self.pieces().concat(),
        }
    }
}

/// Buffered sibling of [`crate::direct::write_response`]: the header and the
/// body frames in one buffer, which each frame is copied into straight from the
/// body.
///
/// The first frame is read before that buffer is made, so the usual response
/// (one frame; a body that knows its size) is one allocation of its exact size.
/// A body of `apart_from` bytes or more which is one frame is not copied at all
/// ([`WireResponse::Apart`]).
///
/// `status == 422` first prefetches whole frames until the total exceeds
/// `MAX_HOIST_BODY_BYTES` (overshooting by at most one frame,
/// [`prefetch_422_body`]): a small body is materialised via [`to_wire_bytes`]
/// so `validation_errors` hoisting is preserved byte-for-byte, while an
/// oversized 422 continues through the ordinary (non-hoisting) drain below —
/// a huge 422 body is never collected just to be skipped by the hoist.
///
/// A body-stream error discards the partial buffer and returns
/// `error_wire(500, ...)` (never a truncated success), a body larger than
/// [`max_buffered_response_bytes`] a `500` naming the limit (before a frame is
/// read when its size hint says so), and a buffer there is no memory for a
/// `500` instead of the abort of the host process.
#[expect(
    clippy::manual_async_fn,
    reason = "an async fn stores an argument used after an await twice (rust-lang/rust#62958)"
)]
pub fn finish_buffered_wire(
    status: u16,
    headers: http::HeaderMap,
    metadata: ResponseMetadata,
    mut body: Body,
    apart_from: usize,
) -> impl Future<Output = WireResponse> {
    async move {
        let max = max_buffered_response_bytes();
        if status == 422 {
            match prefetch_422_body(body).await {
                Prefetched422::Small(bytes) if exceeds_cap(max, 0, bytes.len()) => {
                    return response_too_large_wire(max).into();
                }
                Prefetched422::Small(bytes) => {
                    return to_wire_bytes((status, headers, bytes, metadata)).into();
                }
                Prefetched422::Large(rest) => body = rest,
                Prefetched422::Failed => return error_wire(500, BODY_STREAM_ERROR_MSG).into(),
            }
        }
        let exact = exact_len(&body);
        if exact.is_some_and(|exact| exceeds_cap(max, 0, exact)) {
            return response_too_large_wire(max).into();
        }
        // The wire header with room for `body_room` bytes behind it.
        let start = |body_room: usize| {
            with_wire_header(status, &headers, &metadata, &[], |header| {
                let header = header?;
                let want = header.len().saturating_add(body_room);
                let mut out = Vec::new();
                if out.try_reserve_exact(want).is_err() {
                    return Err(response_alloc_failed_wire(want));
                }
                out.extend_from_slice(header);
                Ok(out)
            })
        };
        // Empty until the first frame is there.
        let mut out = Vec::new();
        let mut body_len = 0;
        // A body that has delivered all it announced and says that it is at its
        // end is not asked for another frame.
        while exact != Some(body_len) || !body.is_end_stream() {
            let data = match body.frame().await {
                Some(Ok(frame)) => frame.into_data().unwrap_or_default(),
                // Nothing has been handed to the caller yet: the partial buffer
                // is discarded, not returned as a shorter body.
                Some(Err(_)) => return error_wire(500, BODY_STREAM_ERROR_MSG).into(),
                None => break,
            };
            if data.is_empty() {
                // Or trailers, which the wire format does not carry.
                continue;
            }
            if exceeds_cap(max, body_len, data.len()) {
                return response_too_large_wire(max).into();
            }
            if body_len == 0 {
                let large = data.len() >= apart_from;
                if large && exact == Some(data.len()) && body.is_end_stream() {
                    return start(0).map_or_else(WireResponse::Whole, |header| {
                        WireResponse::Apart(Box::new((header, data)))
                    });
                }
                match start(exact.unwrap_or(0).max(data.len())) {
                    Ok(header) => out = header,
                    Err(wire) => return wire.into(),
                }
            } else if out.try_reserve(data.len()).is_err() {
                return response_alloc_failed_wire(out.len().saturating_add(data.len())).into();
            }
            out.extend_from_slice(&data);
            body_len += data.len();
        }
        if out.is_empty() {
            return start(0).unwrap_or_else(|wire| wire).into();
        }
        out.into()
    }
}
