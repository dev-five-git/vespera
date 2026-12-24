package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;

/** The stream wrappers of a {@link VesperaRequest} sent with an {@link InputStream} body. */
final class ClientStreamedBody {

    private ClientStreamedBody() {
    }

    /**
     * The request body stream of one {@link VesperaRequest#body(InputStream, String)}
     * call. Admits one send at a time ({@link #claim}), remembers whether the
     * transport touched the stream at all, and the first failure reading it
     * threw (an {@link IOException} or any
     * {@link RuntimeException}, e.g. {@code UncheckedIOException}): the native
     * side swallows that exception (it only ends the request body with an
     * error, and the handler may still answer 200/400), so the send rethrows it
     * after the dispatch.
     */
    static final class ReadTracking extends java.io.FilterInputStream {
        /** Whether a send took this body; guarded by this object (sends may run on any executor thread). */
        private boolean claimed;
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

        /**
         * Take the body for one send.
         *
         * @throws IllegalStateException when another send has it, or used it up
         */
        synchronized void claim() {
            if (claimed) {
                throw new IllegalStateException("the InputStream body was already sent");
            }
            claimed = true;
        }

        /**
         * The send ended. One that never read the body leaves it sendable
         * again. A stream the native side closed during the dispatch is NOT
         * re-armed, even one nothing read: {@link #close()} counts as a use. The
         * dispatch took the stream and closed it when it finished, so a resend
         * would read a stream the native side has already released.
         */
        synchronized void releaseUnread() {
            if (!touched) {
                claimed = false;
            }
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

    /**
     * The body of a streamed response, collected in memory. Up to
     * {@link #FLAT_BYTES} it grows as one array (doubling, like a
     * {@code ByteArrayOutputStream}); beyond that it is kept in
     * {@link #FLAT_BYTES}-sized chunks, and {@link #array()} copies them into one
     * array of the body's exact size. Doubling a large body held two arrays at
     * once and then copied it again to trim the spare capacity: a 12 MiB response
     * allocated about 46 MiB, the chunks about 25 MiB.
     */
    static final class ExposedOutput extends OutputStream {
        /** Unused capacity a finished response may keep; beyond it the body is copied to its exact size. */
        static final int MAX_RETAINED_WASTE = 64 * 1024;

        /** Body bytes held in one growing array before the body switches to chunks. */
        static final int FLAT_BYTES = 1 << 20;

        /** The largest array a body can take ({@link ByteArrayOutputStream}'s bound). */
        private static final long MAX_BODY = Integer.MAX_VALUE - 8L;

        private static final byte[] NONE = {};

        /** Most body bytes this response may collect; {@code 0} = unlimited. */
        private final long limit;
        /** Set once a write was refused because of {@link #limit}. */
        boolean overflowed;
        /** The flat body, or the chunk being filled. Empty until the first byte: a bodyless response allocates nothing. */
        private byte[] buf = NONE;
        /** Bytes used in {@link #buf}. */
        private int count;
        /** The full chunks before {@link #buf}; {@code null} while the body is flat. */
        private List<byte[]> chunks;
        /** Bytes in {@link #chunks} (their lengths: {@link #FLAT_BYTES}, or the flat array {@link #array()} made). */
        private long chunkedBytes;

        ExposedOutput() {
            this(0);
        }

        /**
         * @param limit the buffered-response cap: the bidirectional native path
         *              streams, so it applies no cap of its own, and without
         *              this one a large (or endless, e.g. an event stream)
         *              response would be collected until the heap is exhausted
         */
        ExposedOutput(long limit) {
            this.limit = limit;
        }

        /**
         * Body bytes written so far. A {@code long}: past 2 GiB an {@code int} would
         * wrap negative and the {@link #MAX_BODY} guard of {@link #admit} would pass.
         */
        long size() {
            return chunks == null ? count : chunkedBytes + count;
        }

        private void admit(int more) {
            long size = size();
            if (limit > 0 && size + more > limit) {
                overflowed = true;
                // Reaches the native sink as a failed write: it stops pulling
                // the response body and the dispatch ends.
                throw new java.io.UncheckedIOException(new IOException(
                        "response body exceeds the buffered-response cap of " + limit + " bytes"));
            }
            if (size + more > MAX_BODY) {
                throw new OutOfMemoryError("Required array size too large");
            }
        }

        /**
         * {@link #buf} is full and {@code more} bytes are waiting: grow the flat array, or
         * move on to a new chunk. The first array is as large as the first write (a body
         * delivered in one write, the usual one, is stored in its exact size).
         */
        private void makeRoom(int more) {
            if (chunks == null && buf.length < FLAT_BYTES) {
                long doubled = buf.length == 0 ? 0 : Math.max(8192L, 2L * buf.length);
                buf = java.util.Arrays.copyOf(buf,
                        (int) Math.min(FLAT_BYTES, Math.max(doubled, (long) count + more)));
                return;
            }
            if (chunks == null) {
                chunks = new ArrayList<>();
            }
            chunks.add(buf);
            chunkedBytes += count;
            buf = new byte[FLAT_BYTES];
            count = 0;
        }

        @Override
        public synchronized void write(int b) {
            admit(1);
            if (count == buf.length) {
                makeRoom(1);
            }
            buf[count++] = (byte) b;
        }

        @Override
        public synchronized void write(byte[] b, int off, int len) {
            java.util.Objects.checkFromIndexSize(off, len, b.length);
            admit(len);
            while (len > 0) {
                if (count == buf.length) {
                    makeRoom(len);
                }
                int n = Math.min(len, buf.length - count);
                System.arraycopy(b, off, buf, count, n);
                count += n;
                off += n;
                len -= n;
            }
        }

        long limit() {
            return limit;
        }

        /**
         * Shrink the flat array to the body when more than {@link #MAX_RETAINED_WASTE}
         * bytes of it are unused (one body-sized copy, so a long-lived response
         * never pins up to twice its body). A chunked body is exact in {@link #array()}.
         */
        void trimIfWasteful() {
            if (chunks == null && buf.length - count > MAX_RETAINED_WASTE) {
                buf = java.util.Arrays.copyOf(buf, count);
            }
        }

        /**
         * The array the body is in: its first {@link #size()} bytes are the body.
         * Not a copy while the body is flat; a chunked body is copied once into one
         * array of its exact size (then flat, so repeated calls cost nothing).
         */
        byte[] array() {
            List<byte[]> full = chunks;
            if (full != null) {
                byte[] all = new byte[(int) size()]; // at most MAX_BODY: admit bounds every write
                int p = 0;
                for (byte[] chunk : full) {
                    System.arraycopy(chunk, 0, all, p, chunk.length);
                    p += chunk.length;
                }
                System.arraycopy(buf, 0, all, p, count);
                buf = all;
                count = all.length;
                chunks = null;
                chunkedBytes = 0;
            }
            return buf;
        }

        /** The body as a read-only view of {@link #array()}. */
        ByteBuffer view() {
            return ByteBuffer.wrap(array(), 0, (int) size()).slice().asReadOnlyBuffer();
        }

        /** A copy of the body (diagnostics and tests). */
        byte[] toByteArray() {
            return java.util.Arrays.copyOf(array(), (int) size());
        }
    }
}
