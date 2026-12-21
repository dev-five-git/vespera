package com.devfive.vespera.bridge;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;

/** The stream wrappers of a {@link VesperaRequest} sent with an {@link InputStream} body. */
final class ClientStreamedBody {

    private ClientStreamedBody() {
    }

    /**
     * Remembers whether the transport touched the request body stream at all,
     * and the first failure reading it threw (an {@link IOException} or any
     * {@link RuntimeException}, e.g. {@code UncheckedIOException}): the native
     * side swallows that exception (it only ends the request body with an
     * error, and the handler may still answer 200/400), so the send rethrows it
     * after the dispatch.
     */
    static final class ReadTracking extends java.io.FilterInputStream {
        /** Set by any read, skip or close (a close by the native side is a use too). */
        volatile boolean touched;
        volatile Exception readFailure;
        /**
         * Set by {@link #close()} BEFORE the delegate closes. The native side
         * closes the source once the response drained (the handler will not
         * read more); a read still parked on another thread then fails
         * because of that close (e.g. {@code PipedInputStream}: "Pipe
         * closed"), which is not a request-body failure.
         */
        volatile boolean closed;

        ReadTracking(InputStream in) {
            super(in);
        }

        @Override
        public int read() throws IOException {
            touched = true;
            try {
                return super.read();
            } catch (IOException | RuntimeException e) {
                recordFailure(e);
                throw e;
            }
        }

        @Override
        public int read(byte[] b, int off, int len) throws IOException {
            touched = true;
            try {
                return in.read(b, off, len);
            } catch (IOException | RuntimeException e) {
                recordFailure(e);
                throw e;
            }
        }

        private void recordFailure(Exception e) {
            if (readFailure == null && !closed) {
                readFailure = e;
            }
        }

        @Override
        public long skip(long n) throws IOException {
            touched = true;
            try {
                return super.skip(n);
            } catch (IOException | RuntimeException e) {
                recordFailure(e);
                throw e;
            }
        }

        @Override
        public void close() throws IOException {
            touched = true;
            closed = true;
            super.close();
        }
    }

    /** A {@link ByteArrayOutputStream} whose bytes become the body view without a copy. */
    static final class ExposedOutput extends ByteArrayOutputStream {
        /** Unused capacity a finished response may keep; beyond it the body is copied to its exact size. */
        static final int MAX_RETAINED_WASTE = 64 * 1024;

        ExposedOutput() {
            super(8192);
        }

        /**
         * Shrink the array to the body when more than {@link #MAX_RETAINED_WASTE}
         * bytes of it are unused (one body-sized copy, so a long-lived response
         * never pins up to twice its body).
         */
        void trimIfWasteful() {
            if (buf.length - count > MAX_RETAINED_WASTE) {
                buf = java.util.Arrays.copyOf(buf, count);
            }
        }

        ByteBuffer view() {
            return ByteBuffer.wrap(buf, 0, count).slice().asReadOnlyBuffer();
        }

        /** The array {@link #view()} reads (its first {@code size()} bytes); not a copy. */
        byte[] array() {
            return buf;
        }
    }
}
