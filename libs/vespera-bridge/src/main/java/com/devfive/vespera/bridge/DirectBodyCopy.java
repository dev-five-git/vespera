package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;

/**
 * Body copies between the pooled direct buffers and the servlet streams of the
 * DIRECT path: the response body out of the pooled response buffer, the
 * request body into the pooled request buffer. Each goes straight between the
 * direct buffer and the container when the stream takes a {@code ByteBuffer}
 * (Servlet 6.1, {@link ServletByteBufferWrite} / {@link ServletByteBufferRead}),
 * else through one per-thread heap scratch ({@code Channels.newChannel} would
 * allocate its own temporary heap buffer per call). Neither direction
 * allocates a body-sized array.
 *
 * <p>Not in the Spring-typed {@link WireResponseWriter}, so it stays loadable
 * without Spring on the class path.
 */
final class DirectBodyCopy {
    private DirectBodyCopy() {}

    /**
     * The body scratch: a fixed 16 KiB, filled and written (or read and
     * copied) in a loop. It never grows to the body, so a large body neither
     * allocates a body-sized array nor leaves one behind.
     */
    static final int DIRECT_BODY_SCRATCH = 16 * 1024;

    /** {@link #writeDirectBody(ByteBuffer, OutputStream, BridgeThreadState)} for a caller without the state. */
    static void writeDirectBody(ByteBuffer body, OutputStream out) throws IOException {
        writeDirectBody(body, out,
                body.hasArray() || VesperaDirectBufferPool.currentThreadIsVirtual()
                        ? null : BridgeThreadState.current());
    }

    /**
     * Write {@code body}'s remaining bytes to {@code out}. {@code state}: this
     * thread's, or {@code null} (a virtual thread, which never gets one: the
     * copy then uses a scratch of its own).
     */
    static void writeDirectBody(ByteBuffer body, OutputStream out, BridgeThreadState state) throws IOException {
        if (body.hasArray()) {
            // A heap response (the virtual-thread / oversized fallback): no copy.
            out.write(body.array(), body.arrayOffset() + body.position(), body.remaining());
            body.position(body.limit());
            return;
        }
        if (ServletByteBufferWrite.tryWrite(out, body)) {
            // Servlet 6.1: the direct buffer went straight to the container.
            return;
        }
        writeThroughScratch(body, out, state);
    }

    /** {@link #writeDirectBody(ByteBuffer, OutputStream, BridgeThreadState)} of a direct buffer that {@code out} gets as heap arrays. */
    static void writeThroughScratch(ByteBuffer body, OutputStream out, BridgeThreadState state) throws IOException {
        byte[] scratch = scratch(state, body.remaining());
        while (body.hasRemaining()) {
            int n = Math.min(body.remaining(), scratch.length);
            body.get(scratch, 0, n);
            out.write(scratch, 0, n);
        }
    }

    /** {@code state}'s scratch (created on first use), or a fresh one of at most {@code needed} bytes without a state. */
    private static byte[] scratch(BridgeThreadState state, int needed) {
        if (state == null) {
            return new byte[Math.min(needed, DIRECT_BODY_SCRATCH)];
        }
        byte[] scratch = state.bodyScratch;
        if (scratch == null) {
            scratch = state.bodyScratch = new byte[DIRECT_BODY_SCRATCH];
        }
        return scratch;
    }

    /**
     * Read up to {@code length} bytes of {@code in} into {@code target} at its
     * position, advancing it; stops early only at the end of the stream.
     * Never reads past {@code length}, and leaves {@code target}'s limit as it
     * was. {@code state}: as for {@link #writeDirectBody}.
     *
     * @return the bytes read ({@code < length}: the stream ended early)
     */
    static int readInto(InputStream in, ByteBuffer target, int length, BridgeThreadState state)
            throws IOException {
        int start = target.position();
        int end = start + length;
        if (end > target.limit()) {
            throw new IllegalArgumentException("request body of " + length + " bytes does not fit the "
                    + target.remaining() + " bytes left in the buffer");
        }
        boolean ended = false;
        if (ServletByteBufferRead.takes(in)) {
            // Servlet 6.1: the container copies from its own buffer straight
            // into the direct buffer. Only the returned count is trusted, and
            // the window is set again before every call: the API's own
            // implementation advances the position, while Tomcat's (up to
            // 11.0 at least) leaves the buffer flipped onto the bytes it just
            // stored (position back where it was, limit behind them), so a
            // second call on the buffer as it was left would store over them.
            int limit = target.limit();
            int at = start;
            try {
                while (at < end) {
                    target.limit(end).position(at);
                    int n = ServletByteBufferRead.read(in, target);
                    if (n < 0) {
                        ended = true;
                        break;
                    }
                    if (n == 0 || n > end - at) {
                        // Not what a blocking read may answer with space left
                        // (or more than there was room for): finish through
                        // the array path rather than spin or trust it.
                        break;
                    }
                    at += n;
                }
            } finally {
                target.limit(limit).position(at);
            }
        }
        if (!ended && target.position() < end) {
            byte[] scratch = scratch(state, end - target.position());
            while (target.position() < end) {
                int n = in.read(scratch, 0, Math.min(scratch.length, end - target.position()));
                if (n < 0) {
                    break;
                }
                target.put(scratch, 0, n);
            }
        }
        return target.position() - start;
    }

    /** This thread's body scratch size, {@code 0} when it has none (tests). */
    static int directBodyScratchCapacityForTest() {
        BridgeThreadState state = BridgeThreadState.peek();
        return state == null || state.bodyScratch == null ? 0 : state.bodyScratch.length;
    }
}
