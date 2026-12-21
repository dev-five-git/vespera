package com.devfive.vespera.bridge;

import java.io.OutputStream;
import java.lang.ref.Reference;
import java.nio.ByteBuffer;
import java.util.Objects;
import java.util.function.Consumer;

/**
 * DIRECT overflow stash — natives that keep a response which overflowed the
 * pooled direct out-buffer on the Rust side so it can be fetched or streamed
 * <strong>without re-running the handler</strong>.
 *
 * <p>{@link #dispatchResumableAt0} follows the {@code dispatchDirect}
 * {@code int} protocol ({@code >= 0} complete, {@code Integer.MIN_VALUE}
 * unrepresentable) except on overflow: it returns {@code -(required)} (exact
 * only when {@link #FLAG_EXACT} is set, otherwise a lower bound) and writes a
 * {@link #HANDLE_LEN}-byte handle into {@code out[0..9]} — an 8-byte
 * big-endian token followed by a flags byte.  The token is redeemed exactly
 * once by {@link #fetchAt0} (copy into a bigger buffer; an overflow keeps it
 * stashed under the same token), {@link #stream0} (header-first streaming,
 * same contract as {@link VesperaBridge#dispatchStreamingWithHeader}) or
 * released by {@link #discard0}.  An unredeemed entry expires after the
 * configured TTL ({@code vespera.direct.stash.ttlMillis}, default 30 s).
 *
 * <p><strong>Addresses, not buffers.</strong>  The hot-path natives take the
 * native address and length of the calling thread's pooled direct buffers
 * instead of the {@code ByteBuffer}s, so the Rust side makes no JNI call to
 * resolve them.  Each address is obtained once per buffer allocation through
 * {@link #address0} and cached next to the buffer in {@link BridgeThreadState}.
 * The safety contract the callers here uphold (the Rust side relies on it):
 * <ol>
 *   <li><em>ownership</em> — the memory is the native memory of a direct
 *       buffer this thread owns ({@code ByteBuffer.allocateDirect}): never
 *       moved by the GC, freed only by the buffer's cleaner once the buffer is
 *       unreachable;</li>
 *   <li><em>lifetime</em> — the buffer is held in a local variable and kept
 *       reachable until the native call returned
 *       ({@link Reference#reachabilityFence}); a cached address is used only
 *       with the very buffer object it was resolved from (identity check), so
 *       it never names freed memory;</li>
 *   <li><em>bounds</em> — the input length is checked against the buffer's
 *       capacity and the output length IS its capacity, so Rust never touches
 *       memory outside the allocation;</li>
 *   <li><em>exclusivity</em> — the buffers are thread-confined and the thread
 *       is blocked in the call (the Rust side also rejects overlap).</li>
 * </ol>
 * The public {@link VesperaBridge#dispatchDirect} keeps its
 * {@code ByteBuffer}-taking native (untrusted callers, full validation).
 *
 * <p><strong>Trust boundary.</strong>  {@link #address0},
 * {@link #dispatchResumableAt0} and {@link #fetchAt0} read and write raw
 * memory at the addresses they are given, and nothing on the Rust side can
 * tell a pooled buffer's address from any other number: they are an
 * arbitrary native read/write primitive for whoever can call them.  They are
 * therefore package-private members of this package-private class, called
 * only from the two places above that uphold the contract, and must never be
 * widened, re-exported through a public method that takes an address, or
 * handed out as a method handle ({@code DirectStashVisibilityTest} locks the
 * modifiers).  This is the same trust level as the rest of the process, not
 * a sandbox: code that is already inside the JVM on the class path can load
 * a native library of its own or reflect into this class, so the bridge does
 * not claim to confine it.  The JAR is deliberately <em>not</em> sealed: that
 * would not stop such code either (reflection ignores sealing), while it
 * would break white-box tests that live in this package in another code
 * source.  Run untrusted plugins in a separate process, not behind a package
 * boundary.
 *
 * <p>Retention: the native stash never evicts an entry before its expiry (a
 * handler already ran for it, so evicting it would fail a correct response).
 * Only a <em>fresh</em> overflow is refused, and only past the native ceilings
 * ({@code vespera.direct.stash.maxEntries}, default 4096;
 * {@code vespera.direct.stash.maxBytes}, default 4 &times; the buffered-response
 * cap) — one response larger than the byte ceiling is kept alone when nothing
 * else is held.  The handler has already run for a refused overflow, so it is
 * answered with a complete {@code 500} wire flagged
 * {@code "handler_ran":"true"} instead of a handle: never retry it blindly.
 *
 * <p>{@link #fetchAt0} returns {@code Integer.MIN_VALUE} (the
 * {@code dispatchDirect} "unrepresentable" sentinel) only while the runtime is
 * live and the token is unknown: it expired, was discarded, or was already
 * redeemed.  After runtime shutdown an unknown token answers the same
 * {@code handler_ran} {@code 500} wire instead.
 */
final class DirectStash {
    /** Bytes of the overflow handle written into {@code out}. */
    static final int HANDLE_LEN = 9;
    /** Handle flag: the reported required size is exact. */
    static final int FLAG_EXACT = 1;
    /** Handle flag: the response is an event stream — deliver it with {@link #stream0}. */
    static final int FLAG_STREAM = 2;

    private DirectStash() {}

    /** Native address of a direct buffer ({@code GetDirectBufferAddress}); {@code 0} when not direct. */
    static native long address0(ByteBuffer buf);

    /** Resumable {@code dispatchDirect} over pooled-buffer addresses (see class docs). */
    static native int dispatchResumableAt0(long inAddr, int inLen, long outAddr, int outCap);

    /** Continue stashed response {@code token} into the region at {@code outAddr} (see class docs). */
    static native int fetchAt0(long token, long outAddr, int outCap);

    /** Stream stashed response {@code token}: header consumer first, then the body. */
    static native void stream0(long token, Consumer<byte[]> headerConsumer, OutputStream out);

    /** Drop stashed response {@code token} (no-op when unknown). */
    static native void discard0(long token);

    /**
     * {@link #dispatchResumableAt0} as the Java callers see it.  A Rust panic
     * that escaped the dispatch's own guards is thrown as a
     * {@code RuntimeException} and its {@code out} handle is zeroed, so no stash
     * entry is named.  The handler may already have run, so the failure is
     * reported as a {@link VesperaDirectBufferPool.ResponseLostException}: the
     * proxy answers {@code 500} flagged {@code handler_ran} and never retries
     * it blindly.  Only the native call is wrapped; argument checks stay outside.
     */
    static int resumableAt(long inAddr, int inLen, long outAddr, int outCap) {
        try {
            return dispatchResumableAt0(inAddr, inLen, outAddr, outCap);
        } catch (RuntimeException failure) {
            throw engineFailure("dispatch", failure);
        }
    }

    /**
     * {@link #fetchAt0} with the mapping of {@link #resumableAt}: a Rust panic
     * while a stashed body is read means the handler ran and its response is
     * lost.  The caller discards the stash entry.
     */
    static int fetchAt(long token, long outAddr, int outCap) {
        try {
            return fetchAt0(token, outAddr, outCap);
        } catch (RuntimeException failure) {
            throw engineFailure("fetch of a stashed response", failure);
        }
    }

    /** The {@link VesperaDirectBufferPool.ResponseLostException} for a native {@code RuntimeException}. */
    static VesperaDirectBufferPool.ResponseLostException engineFailure(
            String operation, RuntimeException cause) {
        return new VesperaDirectBufferPool.ResponseLostException(
                "panic in the Rust engine during a DIRECT " + operation
                + ": the handler may have run and its response is lost", cause);
    }

    /** {@link #address0}, rejecting a buffer without a native address. */
    static long address(ByteBuffer buf) {
        long address = address0(Objects.requireNonNull(buf, "buffer"));
        if (address == 0) {
            throw new IllegalArgumentException("not a direct ByteBuffer");
        }
        return address;
    }

    /**
     * {@link #dispatchResumableAt0} over caller-supplied direct buffers whose
     * addresses are resolved per call (tests, non-pooled callers); the caller
     * validated them.
     */
    static int dispatchResumable0(ByteBuffer in, int inLen, ByteBuffer out) {
        Objects.checkFromIndexSize(0, inLen, in.capacity());
        try {
            return resumableAt(address(in), inLen, address(out), out.capacity());
        } finally {
            Reference.reachabilityFence(in);
            Reference.reachabilityFence(out);
        }
    }

    /** {@link #fetchAt0} into a caller-supplied direct buffer (address resolved per call). */
    static int fetch0(long token, ByteBuffer out) {
        try {
            return fetchAt(token, address(out), out.capacity());
        } finally {
            Reference.reachabilityFence(out);
        }
    }

    /** Token from an overflow handle in {@code out} ({@code 0} = none). */
    static long token(ByteBuffer out) {
        return out.capacity() >= HANDLE_LEN ? out.getLong(0) : 0L;
    }

    /** Flags byte from an overflow handle in {@code out}. */
    static int flags(ByteBuffer out) {
        return out.capacity() >= HANDLE_LEN ? out.get(8) & 0xFF : 0;
    }

    /** {@link VesperaDirectBufferPool.DirectDispatcher} over the resumable symbol (validated). */
    static int dispatchResumable(ByteBuffer in, int inLen, ByteBuffer out) {
        BridgeInputChecks.requireDirectBuffers(in, inLen, out);
        return dispatchResumable0(in, inLen, out);
    }

    /**
     * The pooled resumable dispatcher: with the pool's {@link BridgeThreadState}
     * the buffers' cached addresses are used (no per-dispatch JNI resolution);
     * without it, {@link #dispatchResumable}.
     */
    static final VesperaDirectBufferPool.DirectDispatcher RESUMABLE =
            new VesperaDirectBufferPool.DirectDispatcher() {
                @Override
                public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
                    return dispatchResumable(in, inLen, out);
                }

                @Override
                public int dispatch(BridgeThreadState state, ByteBuffer in, int inLen, ByteBuffer out) {
                    // Bounds (class docs, point 3): the request lies inside `in`.
                    Objects.checkFromIndexSize(0, inLen, in.capacity());
                    long inAddr = state.requestAddress(in);
                    long outAddr = state.responseAddress(out);
                    try {
                        return resumableAt(inAddr, inLen, outAddr, out.capacity());
                    } finally {
                        // Lifetime (point 2): both buffers outlive the call.
                        Reference.reachabilityFence(in);
                        Reference.reachabilityFence(out);
                    }
                }
            };

    /** Operations on a stashed response; replaceable in tests. */
    interface Ops {
        int fetch(long token, ByteBuffer out);

        /** {@link #fetch(long, ByteBuffer)} into {@code state}'s pooled response buffer {@code out}. */
        default int fetch(BridgeThreadState state, long token, ByteBuffer out) {
            return fetch(token, out);
        }

        void stream(long token, Consumer<byte[]> headerConsumer, OutputStream out);

        void discard(long token);
    }

    /** The native-backed {@link Ops}. */
    static final Ops NATIVE = new Ops() {
        @Override
        public int fetch(long token, ByteBuffer out) {
            return fetch0(token, out);
        }

        @Override
        public int fetch(BridgeThreadState state, long token, ByteBuffer out) {
            long outAddr = state.responseAddress(out);
            try {
                return fetchAt(token, outAddr, out.capacity());
            } finally {
                Reference.reachabilityFence(out);
            }
        }

        @Override
        public void stream(long token, Consumer<byte[]> headerConsumer, OutputStream out) {
            stream0(token, headerConsumer, out);
        }

        @Override
        public void discard(long token) {
            discard0(token);
        }
    };
}
