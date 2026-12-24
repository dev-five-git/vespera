package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;

import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;

/**
 * The servlet request body of a {@link DispatchMode#DIRECT} dispatch, read
 * straight into the pooled direct request buffer behind the encoded wire
 * header: no body-sized {@code byte[]} per request (the largest per-request
 * allocation the DIRECT path had: the body itself).
 *
 * <p>Only for a body {@link ProxyRequestBody#singleCopy} accepts (a declared
 * length within the gates, not a form or multipart body, which keep the
 * consumed-body recovery of {@link ProxyRequestBody#readBody}); every other
 * body is read into an array as before. A body that ends before its declared
 * length is answered {@code 400} and nothing is dispatched, exactly as on the
 * array path; one that goes on behind it is handed to that path
 * ({@link ProxyRequestBody.LongerBody}).
 *
 * <p>The paths that need the body as an array get one from {@link #toBytes()}:
 * the heap fallback (a request larger than the pool cap) reads it then, and a
 * re-run after the pooled dispatch (the stash-less overflow fallback, which
 * streams the request again) copies it back out of the pooled buffer, which
 * still holds it: this thread dispatched nothing since.
 */
final class DirectRequestBody implements VesperaDirectBufferPool.PooledBody {

    /**
     * An {@link IOException} of the request stream, carried out of the pooled
     * dispatch (whose seams declare none) and rethrown as itself by
     * {@link DirectModeDispatcher}. Stackless: the cause has the trace.
     */
    static final class ReadFailure extends RuntimeException {
        private static final long serialVersionUID = 1L;

        ReadFailure(IOException cause) {
            super(cause.getMessage(), cause, false, false);
        }

        @Override
        public synchronized IOException getCause() {
            return (IOException) super.getCause();
        }
    }

    private final HttpServletRequest request;
    private final RequestShape shape;
    private final long cap;
    private final int length;
    private final ProxyExchange exchange;
    /** The buffer the body was written to and where, once {@link #writeTo} delivered it. */
    private ByteBuffer written;
    private int writtenAt;
    /** The body as an array, once {@link #toBytes()} produced one. */
    private byte[] bytes;

    /**
     * @param exchange marked {@code reachedRust} once the whole body was read
     *                 (a request refused for its body never reached Rust);
     *                 {@code null} in tests
     */
    DirectRequestBody(HttpServletRequest request, RequestShape shape, long maxBufferedRequestBytes,
            ProxyExchange exchange) {
        this.request = request;
        this.shape = shape;
        this.cap = maxBufferedRequestBytes;
        this.length = (int) shape.contentLength;
        this.exchange = exchange;
    }

    @Override
    public int length() {
        return length;
    }

    @Override
    public void writeTo(ByteBuffer target, BridgeThreadState state) {
        if (bytes != null) {
            // Already read into an array (a fallback asked first).
            target.put(bytes);
            return;
        }
        int at = target.position();
        int read;
        byte[] longer = null;
        try (InputStream in = request.getInputStream()) {
            read = DirectBodyCopy.readInto(in, target, length, state);
            if (read == length) {
                longer = ProxyRequestBody.pastDeclared(request, in, length, cap);
            }
        } catch (IOException failure) {
            throw new ReadFailure(failure);
        }
        if (read < length) {
            throw ProxyRequestBody.shortBody(read, length);
        }
        if (longer != null) {
            target.get(at, longer, 0, length);
            throw new ProxyRequestBody.LongerBody(longer);
        }
        written = target;
        writtenAt = at;
        reached();
    }

    @Override
    public byte[] toBytes() {
        byte[] body = bytes;
        if (body != null) {
            return body;
        }
        if (written != null) {
            body = new byte[length];
            written.get(writtenAt, body, 0, length);
        } else {
            try {
                // Not a form or multipart body, so this is the plain bounded
                // read, with its short-body 400.
                body = ProxyRequestBody.readBody(request, shape, cap);
            } catch (IOException failure) {
                throw new ReadFailure(failure);
            }
            if (body.length != length) {
                throw new ProxyRequestBody.LongerBody(body);
            }
            reached();
        }
        bytes = body;
        return body;
    }

    private void reached() {
        if (exchange != null) {
            exchange.reachedRust = true;
        }
    }
}
