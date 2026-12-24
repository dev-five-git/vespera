package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.util.Objects;
import java.util.concurrent.atomic.AtomicIntegerFieldUpdater;

/**
 * Request-body gate handed to the bidirectional streaming dispatch in place
 * of the raw servlet {@link InputStream}.
 *
 * <p>The Rust side pulls the request body from a blocking producer thread.
 * When the handler finishes without consuming the whole body, the dispatch
 * closes the source and joins the producer only for a bounded grace period;
 * a producer still parked in {@code read} is then <em>detached</em> and may
 * keep reading after {@code dispatchFullStreaming*} has returned.  Servlet
 * input streams are not thread-safe and, on a keep-alive connection, bytes
 * read after the exchange ended could belong to the next request.
 *
 * <p>The gate makes that safe from the Java side:
 * <ul>
 *   <li>it counts reads currently in flight on the delegate;</li>
 *   <li>{@link #detach()} (called once the native dispatch returned) and
 *       {@link #close()} close the gate, after which every read returns
 *       {@code -1} <em>without touching</em> the servlet stream;</li>
 *   <li>{@link #detach()} reports whether a read was still in flight, so the
 *       caller can mark the connection non-reusable
 *       ({@code Connection: close}).</li>
 * </ul>
 *
 * <p>It also holds the body to its declared {@code Content-Length}: a servlet
 * filter that read (part of) the body leaves a stream that just ends early,
 * which Rust would take for a complete, shorter body. Such an end is an
 * {@link IOException}, so the handler sees a failed body (the buffered modes
 * answer {@code 400}, see {@link ProxyRequestBody#shortBody}).
 */
final class GatedRequestInputStream extends InputStream {

    private static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());

    private final InputStream delegate;
    /** Reads in flight on the delegate (a field updater: no AtomicInteger per request). */
    private volatile int inFlight;
    private static final AtomicIntegerFieldUpdater<GatedRequestInputStream> IN_FLIGHT =
            AtomicIntegerFieldUpdater.newUpdater(GatedRequestInputStream.class, "inFlight");
    private volatile boolean closed;
    /** Whether a read failure was logged (at most once per stream). */
    private volatile boolean readFailureLogged;
    /** Declared body length; {@code <= 0}: the stream may end anywhere. */
    private final long declared;
    /** Bytes read so far (one reader at a time; {@link #inFlight} orders readers on different threads). */
    private long delivered;

    GatedRequestInputStream(InputStream delegate) {
        this(delegate, -1);
    }

    /** @param declaredLength the request's {@code Content-Length}, {@code -1} when it declares none */
    GatedRequestInputStream(InputStream delegate, long declaredLength) {
        this.delegate = Objects.requireNonNull(delegate, "delegate");
        this.declared = declaredLength;
    }

    @Override
    public int read() throws IOException {
        if (closed) {
            return -1;
        }
        IN_FLIGHT.incrementAndGet(this);
        try {
            if (closed) {
                return -1;
            }
            int value = delegate.read();
            count(value < 0 ? -1 : 1);
            return value;
        } catch (IOException failure) {
            logReadFailure(failure);
            throw failure;
        } finally {
            IN_FLIGHT.decrementAndGet(this);
        }
    }

    @Override
    public int read(byte[] b, int off, int len) throws IOException {
        Objects.checkFromIndexSize(off, len, b.length);
        if (closed) {
            return -1;
        }
        if (len == 0) {
            return 0;
        }
        IN_FLIGHT.incrementAndGet(this);
        try {
            return closed ? -1 : count(delegate.read(b, off, len));
        } catch (IOException failure) {
            logReadFailure(failure);
            throw failure;
        } finally {
            IN_FLIGHT.decrementAndGet(this);
        }
    }

    /** Accounts for one delegate read ({@code -1}: its end of stream) and returns it. */
    private int count(int read) throws IOException {
        if (read >= 0) {
            delivered += read;
        } else if (delivered < declared) {
            throw new IOException(ProxyRequestBody.shortBodyMessage(delivered, declared));
        }
        return read;
    }

    /**
     * The diagnostic for a failed body read (typically a client that aborted
     * its upload), once per stream at DEBUG. The native pull clears the Java
     * exception and aborts the request body without printing it, so this is
     * the only trace, and it goes through the host's logging configuration.
     */
    private void logReadFailure(IOException failure) {
        if (readFailureLogged) {
            return;
        }
        readFailureLogged = true;
        if (LOG.isLoggable(System.Logger.Level.DEBUG)) {
            LOG.log(System.Logger.Level.DEBUG,
                    "vespera: reading the streamed request body failed; the request body is aborted", failure);
        }
    }

    @Override
    public int available() throws IOException {
        if (closed) {
            return 0;
        }
        // Counted like a read: detach() must see a delegate call in flight.
        IN_FLIGHT.incrementAndGet(this);
        try {
            return closed ? 0 : delegate.available();
        } finally {
            IN_FLIGHT.decrementAndGet(this);
        }
    }

    /**
     * Close the gate and forward the close to the servlet stream (the native
     * dispatch calls this to unblock a producer parked in {@code read}).
     */
    @Override
    public void close() throws IOException {
        closed = true;
        delegate.close();
    }

    /**
     * Close the gate without touching the delegate.  Returns {@code true}
     * when a read on the delegate was still in flight — the servlet stream
     * position is then unknown and the connection must not be reused.
     */
    boolean detach() {
        closed = true;
        return inFlight > 0;
    }

    /** The proxy's answer to a body that turned out to be consumed while Rust read it, else {@code null}. */
    RuntimeException rejection() {
        return MultipartBodySupport.consumedWhileRead(delegate);
    }

    /** Whether the gate is closed (reads return {@code -1}). */
    boolean isClosed() {
        return closed;
    }
}
