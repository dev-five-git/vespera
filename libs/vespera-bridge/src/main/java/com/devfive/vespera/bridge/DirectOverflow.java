package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;

import com.devfive.vespera.bridge.VesperaBridge.BufferTooSmallException;

/**
 * What {@link VesperaDirectBufferPool} does with a response that did not fit
 * the pooled response buffer: fetch it from the native overflow stash into a
 * grown buffer (the handler ran once), hand a response beyond the pool cap or
 * an event stream to the caller to stream, or, without a stash handle, the
 * legacy re-dispatch. Split out of the pool class (file-size cap); the policy
 * is described at {@code VesperaDirectBufferPool#dispatchViaPool}.
 */
final class DirectOverflow {
    private DirectOverflow() {}

    /**
     * Copy a stashed overflow into a grown {@code pool[1]}; returns its length.
     * When the grown buffer cannot be allocated (direct memory exhausted) the
     * entry is kept and handed to the caller like a response beyond the pool
     * cap: the proxy streams it from the stash through heap chunks, so the
     * response of a handler that already ran is still delivered.
     */
    static int fetchStashed(
            BridgeThreadState state, ByteBuffer[] pool, int required, long token, int flags,
            DirectStash.Ops stash, boolean keepStash) {
        boolean eventStream = (flags & DirectStash.FLAG_STREAM) != 0;
        OutOfMemoryError directMemoryExhausted = null;
        try {
            while (!eventStream && required <= VesperaDirectBufferPool.DIRECT_MAX_CAPACITY) {
                if (pool[1].capacity() < required) {
                    try {
                        VesperaDirectBufferPool.growResponse(state, pool, required);
                    } catch (OutOfMemoryError exhausted) {
                        directMemoryExhausted = exhausted;
                        break;
                    }
                }
                int n = stash.fetch(state, token, pool[1]);
                if (n >= 0) {
                    return n;
                }
                if (n == Integer.MIN_VALUE) {
                    throw new VesperaDirectBufferPool.ResponseLostException(
                            "vespera DIRECT overflow stash entry expired before it was fetched");
                }
                // An inexact (lower-bound) size can stay short of the real
                // length; at the cap there is no bigger buffer to try.
                required = pool[1].capacity() == VesperaDirectBufferPool.DIRECT_MAX_CAPACITY
                        ? Math.max(-n, VesperaDirectBufferPool.DIRECT_MAX_CAPACITY + 1)
                        : Math.max(-n, pool[1].capacity() + 1);
            }
        } catch (Throwable failure) {
            // A failing fetch...: nobody will fetch this entry any more, so
            // free the finished response natively now instead of holding it
            // until its TTL.
            try {
                stash.discard(token);
            } catch (Throwable discardFailure) {
                failure.addSuppressed(discardFailure);
            }
            throw failure;
        }
        StashedOverflowException stashed =
                new StashedOverflowException(required, token, eventStream, stash);
        if (keepStash) {
            throw stashed;
        }
        try {
            stashed.discard();
        } catch (Throwable discardFailure) {
            if (directMemoryExhausted == null) {
                throw discardFailure;
            }
            directMemoryExhausted.addSuppressed(discardFailure);
        }
        if (directMemoryExhausted != null) {
            // No caller to stream it (the public pooled API): the Error stands.
            throw directMemoryExhausted;
        }
        throw new BufferTooSmallException(required);
    }

    /** Legacy overflow: re-run the dispatch into a grown buffer when permitted. */
    static int redispatch(
            BridgeThreadState state, ByteBuffer[] pool, int reqLen, int required, boolean retryOnOverflow,
            VesperaDirectBufferPool.DirectDispatcher dispatcher, DirectStash.Ops stash) {
        if (!retryOnOverflow) {
            throw new BufferTooSmallException(required);
        }
        if (required > VesperaDirectBufferPool.DIRECT_MAX_CAPACITY) {
            // Response exceeds the pooled direct buffer's hard cap. Do NOT
            // heap-buffer the whole response via dispatchBytes — that
            // defeats streaming and risks an OOM spike on large downloads.
            // Surface the overflow so the caller re-routes this request
            // through response streaming.
            throw new BufferTooSmallException(required);
        }
        try {
            VesperaDirectBufferPool.growResponse(state, pool, required);
        } catch (OutOfMemoryError directMemoryExhausted) {
            // Nothing re-ran yet: let the caller stream the re-run instead.
            BufferTooSmallException overflow = new BufferTooSmallException(required);
            overflow.addSuppressed(directMemoryExhausted);
            throw overflow;
        }
        int n = dispatcher.dispatch(state, pool[0], reqLen, pool[1]);
        if (n == Integer.MIN_VALUE) {
            throw VesperaDirectBufferPool.responseExceedsTwoGiBException();
        }
        if (n < 0) {
            // A second overflow is legitimate: the retry re-ran the
            // handler, and a non-deterministic handler may produce a
            // larger response this time.  Surface the new exact size
            // instead of retrying unboundedly. A stash handle the retry left
            // is released now, as fetchStashed does, not held until its TTL.
            if (stash != null && DirectStash.token(pool[1]) != 0L) {
                stash.discard(DirectStash.token(pool[1]));
            }
            throw new BufferTooSmallException(-n);
        }
        return n;
    }
}
