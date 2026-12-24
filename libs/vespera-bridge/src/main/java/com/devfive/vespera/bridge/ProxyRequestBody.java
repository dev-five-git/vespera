package com.devfive.vespera.bridge;

import jakarta.servlet.ServletRequestWrapper;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.springframework.http.HttpStatus;
import org.springframework.http.HttpStatusCode;
import org.springframework.web.server.ResponseStatusException;

import java.io.IOException;
import java.io.InputStream;
import java.util.Arrays;

/**
 * Buffered request-body reading of {@link VesperaProxyController}: the
 * {@code max-buffered-request-bytes} cap, the single-array / frame bounds,
 * consumed form / multipart recovery, short-body detection, and the
 * single-copy path that reads the servlet stream straight into the wire
 * request array.
 *
 * <p>Package-private: an internal collaborator of the proxy controller (split
 * out of it to keep the controller under the repository's file-size cap).
 */
final class ProxyRequestBody {

    private ProxyRequestBody() {}

    /**
     * Built-in bound (64 MiB) of {@link #readBufferedBody} when
     * {@code vespera.bridge.max-buffered-request-bytes} is {@code 0}
     * (unlimited).  Up to it, a known {@code Content-Length} is trusted to
     * size the result exactly (read through {@code readNBytes}, which copies
     * the chunks it reads once); an unknown length is read with a bounded
     * {@code readNBytes(MAX_FIXED_BODY + 1)} and answered {@code 413} above
     * it (the message then names this bound, as the effective cap); a known
     * length above it is read up to the frame bound
     * ({@link VesperaWireCodec#MAX_FRAME_BODY}), stopping at the actual
     * {@code Content-Length}, and a declared length above the frame bound is
     * answered {@code 413} before any read.  With a positive cap every read is
     * bounded by that cap instead.
     */
    static final int MAX_FIXED_BODY = 64 * 1024 * 1024;

    /**
     * 413 as a raw status code: {@code HttpStatus.CONTENT_TOO_LARGE} only exists
     * in Spring Framework 7 (6.x calls it {@code PAYLOAD_TOO_LARGE}), so naming
     * either constant would break the other supported Spring Boot line.
     */
    private static final HttpStatusCode CONTENT_TOO_LARGE = HttpStatusCode.valueOf(413);

    /**
     * Largest declared {@code Content-Length} read into one exactly-sized
     * array allocated up front (the default SYNC gate, 256 KiB): above it the
     * array grows with the bytes that actually arrive, so a client declaring a
     * large length it never sends cannot make the proxy allocate it.
     */
    static final long EXACT_READ_GATE = SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES;

    /**
     * Whether the body of {@code shape} is read straight into the wire request
     * array ({@link #encodeWithBody}) instead of a body-sized array first: a
     * declared {@code 0 < Content-Length <= cap} (any length when {@code cap}
     * is {@code 0}) that is also {@code <= min(gate, EXACT_READ_GATE)} — the
     * declared length is allocated up front, before a byte arrives, so the
     * bound is what a client that lies about its length can make the proxy
     * allocate; {@code gate} is the resolver's SYNC gate, which a user may
     * raise, so it only ever lowers the built-in bound — and not
     * a form or multipart body (those keep the consumed-body recovery of
     * {@link #readBody}).
     */
    static boolean singleCopy(HttpServletRequest request, RequestShape shape, long cap, long gate) {
        long contentLength = shape.contentLength;
        return contentLength > 0
                && contentLength <= Math.min(gate, EXACT_READ_GATE)
                && (cap <= 0 || contentLength <= cap)
                && contentLength <= VesperaWireCodec.MAX_FRAME_BODY
                && !FormBodySupport.isFormUrlEncoded(request)
                && !MultipartBodySupport.isMultipart(request);
    }

    /**
     * The wire request with the body of {@code request} (eligible per
     * {@link #singleCopy}) read straight into it: one wire-sized array, no
     * body-sized array or chunk copies.  A body that ends before its declared
     * length is answered {@code 400}, exactly like {@link #readBody}; one that
     * goes on is a {@link LongerBody}, bounded by {@code cap}.
     */
    static byte[] encodeWithBody(String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, HttpServletRequest request, RequestShape shape, long cap)
            throws IOException {
        int length = (int) shape.contentLength;
        ServletBodyReader reader = new ServletBodyReader(request, length, cap);
        byte[] wire = VesperaWireCodec.encodeRequest(appName, method, path, query, headers, length, reader);
        if (reader.failure != null) {
            throw reader.failure;
        }
        if (reader.read < length) {
            throw shortBody(reader.read, shape.contentLength);
        }
        if (reader.longer != null) {
            throw new LongerBody(reader.longer);
        }
        return wire;
    }

    /** Reads the servlet body into the wire array; the codec's callback cannot throw I/O errors. */
    private static final class ServletBodyReader implements VesperaWireCodec.BodyWriter {
        private final HttpServletRequest request;
        private final int length;
        private final long cap;
        int read;
        byte[] longer;
        IOException failure;

        ServletBodyReader(HttpServletRequest request, int length, long cap) {
            this.request = request;
            this.length = length;
            this.cap = cap;
        }

        @Override
        public void writeTo(byte[] wire, int offset) {
            try (InputStream in = request.getInputStream()) {
                // Stops at `length` bytes or EOF: never reads past the declared length.
                read = in.readNBytes(wire, offset, length);
                if (read == length) {
                    longer = pastDeclared(request, in, length, cap);
                    if (longer != null) {
                        System.arraycopy(wire, offset, longer, 0, length);
                    }
                }
            } catch (IOException ioFailure) {
                failure = ioFailure;
            }
        }
    }

    /**
     * The whole body of a request that turned out longer than it declares
     * ({@link #pastDeclared}), for the array path, which forwards the real
     * length. Stackless: control flow of the paths that read a body straight
     * into a frame whose header is encoded already.
     */
    static final class LongerBody extends RuntimeException {
        private static final long serialVersionUID = 1L;
        final transient byte[] body;

        LongerBody(byte[] body) {
            super("request body longer than declared", null, false, false);
            this.body = body;
        }
    }

    /**
     * What {@code in} holds behind the {@code declared} bytes already read:
     * {@code null} for nothing, else the body's array with that rest in place
     * and the first {@code declared} bytes for the caller to fill.
     *
     * <p>A container ends its stream at the declared length. A servlet filter
     * that unpacks or rewrites the body and overrides only
     * {@code getInputStream()} (the usual request-decompression wrapper) leaves
     * the client's {@code Content-Length} in place, which Spring's own
     * converters never look at: cut there, Rust got a truncated body that
     * looked complete. So only a wrapped request is asked, and not when its
     * stream still is Tomcat's (Spring Security wraps every request).
     */
    static byte[] pastDeclared(HttpServletRequest request, InputStream in, int declared, long cap)
            throws IOException {
        if (!(request instanceof ServletRequestWrapper)
                || in.getClass().getName().startsWith("org.apache.catalina.")) {
            return null;
        }
        int next = in.read();
        if (next < 0) {
            return null;
        }
        // The declared length says nothing: bounded like a body without one.
        long bound = cap > 0 ? Math.min(cap, VesperaWireCodec.MAX_FRAME_BODY) : MAX_FIXED_BODY;
        byte[] rest = in.readNBytes((int) Math.max(0, bound - declared));
        if (declared + 1L + rest.length > bound) {
            throw cap <= 0 ? undeclaredAboveDefaultBufferedLimit()
                    : cap > bound ? undeclaredAboveFrameBound(cap, bound) : undeclaredPayloadTooLarge(cap);
        }
        byte[] body = new byte[declared + 1 + rest.length];
        body[declared] = (byte) next;
        System.arraycopy(rest, 0, body, declared + 1, rest.length);
        return body;
    }

    /** {@link #readBody(HttpServletRequest, RequestShape, long)} without a cap, for the request's own shape. */
    static byte[] readBody(HttpServletRequest request) throws IOException {
        return readBody(request, 0);
    }

    /** {@link #readBody(HttpServletRequest, RequestShape, long)} for the request's own shape. */
    static byte[] readBody(HttpServletRequest request, long maxBufferedRequestBytes)
            throws IOException {
        return readBody(request, RequestShape.from(request), maxBufferedRequestBytes);
    }

    static byte[] readBody(
            HttpServletRequest request, RequestShape shape, long maxBufferedRequestBytes)
            throws IOException {
        // Provably bodyless requests skip the servlet InputStream
        // acquisition + readAllBytes allocations entirely. This covers
        // both Content-Length: 0 AND length-less GET/HEAD/OPTIONS (the
        // hottest path — the small safe GETs the SmartDispatch
        // resolver routes through DIRECT, which previously still paid a
        // getInputStream()+readAllBytes() round-trip on an empty body).
        if (shape.definitelyBodyless) {
            return VesperaWireCodec.EMPTY_BODY;
        }
        long contentLength = shape.contentLength;
        long cap = Math.max(0, maxBufferedRequestBytes);
        if (cap > 0 && contentLength > cap) {
            throw payloadTooLarge(contentLength, cap);
        }
        // A buffered body must fit a single Java byte[] (≈ 2 GiB). A larger
        // known Content-Length can never be materialised here, so reject it
        // (413) instead of letting readAllBytes()/readNBytes() attempt an
        // impossible allocation and throw OutOfMemoryError. Such requests must
        // go through BIDIRECTIONAL_STREAMING. The bound leaves room for the
        // wire header (VesperaWireCodec.MAX_FRAME_BODY), so a body whose frame
        // could not be encoded is refused here, not after ~2 GiB was read.
        if (contentLength > VesperaWireCodec.MAX_FRAME_BODY) {
            throw declaredAboveFrameBound(contentLength, cap, VesperaWireCodec.MAX_FRAME_BODY);
        }
        // Whether a filter drained the stream before the proxy read it only
        // matters for a form (rebuilt from parameters) or multipart (refused)
        // body; any other body skips the probe (Tomcat's isFinished()
        // allocates and dispatches a container action per call).
        boolean recoverable = FormBodySupport.isFormUrlEncoded(request)
                || MultipartBodySupport.isMultipart(request);
        byte[] raw;
        boolean drainedBeforeRead;
        try (InputStream in = request.getInputStream()) {
            drainedBeforeRead = recoverable && FormBodySupport.drainedBeforeRead(in);
            raw = readBufferedBody(in, contentLength, cap, VesperaWireCodec.MAX_FRAME_BODY);
            if (contentLength > 0 && raw.length == contentLength) {
                byte[] longer = pastDeclared(request, in, raw.length, cap);
                if (longer != null) {
                    System.arraycopy(raw, 0, longer, 0, raw.length);
                    raw = longer;
                }
            }
        }
        // Spring's FormContentFilter / an earlier getParameter() call may have
        // consumed a form-urlencoded body into request parameters already.
        byte[] body = FormBodySupport.recoverConsumedBody(request, raw, contentLength, drainedBeforeRead);
        // A multipart body parsed into parts cannot be rebuilt: fail loudly.
        MultipartBodySupport.rejectIfConsumed(request, shape, body, drainedBeforeRead);
        // The container ended a body of known length early (client gone, or a
        // truncated upload). forwardedContentLength would rewrite the length to
        // the short size, so Rust would see a complete-looking request: refuse it.
        // A rebuilt form body (a different array) is the legitimate short case.
        if (body == raw && contentLength > 0 && raw.length < contentLength) {
            // Drained before the proxy read it: the server consumed a form with no parameters to
            // rebuild from, so it is a 500 with a WARN, not a 400 blaming the client's short body.
            if (drainedBeforeRead && FormBodySupport.isFormUrlEncoded(request)) {
                throw FormBodySupport.consumed(request);
            }
            throw shortBody(raw.length, contentLength);
        }
        return body;
    }

    /** {@code 400} for a body of known length that ended early (client-triggerable: stackless). */
    static ResponseStatusException shortBody(long read, long contentLength) {
        return new ProxyRejection(HttpStatus.BAD_REQUEST, shortBodyMessage(read, contentLength));
    }

    static String shortBodyMessage(long read, long contentLength) {
        return "request body ended after " + read + " of the declared " + contentLength + " bytes";
    }

    /**
     * The status a request ends with when the <em>container</em> could not read
     * its body: {@code 499} for a client that went away, {@code 408} for a body
     * that stalled (Tomcat marks it on {@code response}, then throws the same
     * exception), {@code 400} for malformed chunks. {@code 0} for every other
     * failure, that of a stream a servlet filter put in place (a corrupt gzip
     * body, a store that dropped its connection): the client is still connected
     * and waits for an answer.
     *
     * <p>By class name, a container being no dependency of the bridge, and not
     * with Spring's {@code DisconnectedClientHelper}: that takes any
     * {@code EOFException} (a truncated gzip body) and any connection reset for
     * a client that went away. Spring 6.2's {@code DefaultHandlerExceptionResolver}
     * does ask it and then leaves the response alone, so such a failure must
     * not be rethrown either: the client got an empty {@code 200}.
     */
    static int endedByContainer(IOException failure, HttpServletResponse response) {
        for (Throwable cause = failure; cause != null; cause = cause.getCause()) {
            switch (cause.getClass().getName()) {
                case "org.apache.catalina.connector.ClientAbortException", "org.eclipse.jetty.io.EofException" -> {
                    return response.getStatus() == 408 ? 408 : VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST;
                }
                case "org.apache.coyote.BadRequestException", "org.eclipse.jetty.http.BadMessageException" -> {
                    return Math.max(400, response.getStatus());
                }
                default -> { }
            }
        }
        return 0;
    }

    /** {@link #readBufferedBody(InputStream, long, long, long)} with the production frame bound. */
    static byte[] readBufferedBody(InputStream in, long contentLength, long cap)
            throws IOException {
        return readBufferedBody(in, contentLength, cap, VesperaWireCodec.MAX_FRAME_BODY);
    }

    /**
     * {@code 413} for a declared length the single-array bound cannot hold;
     * names the built-in bound, never a {@code max-buffered-request-bytes}
     * value the user did not set.
     */
    static ResponseStatusException declaredAboveSingleArrayBound(long actualBytes, long cap) {
        return declaredAboveFrameBound(actualBytes, cap, VesperaWireCodec.MAX_FRAME_BODY);
    }

    /**
     * Read a buffered request body from {@code in} under the cap and the frame
     * bound (tests pass a small {@code frameBound}; production passes
     * {@link VesperaWireCodec#MAX_FRAME_BODY}).
     */
    static byte[] readBufferedBody(InputStream in, long contentLength, long cap, long frameBound)
            throws IOException {
        if (cap > 0 && contentLength <= 0) {
            // An undeclared body is read one byte past the lower of the cap and the frame
            // bound, so an over-long one is detected exactly and never buffered to the
            // ~2 GiB array ceiling only to fail when its wire frame is encoded.
            long cappedPlusOne = cap == Long.MAX_VALUE ? Long.MAX_VALUE : cap + 1;
            long effectiveLimit = Math.min(cappedPlusOne, frameBound + 1);
            byte[] body = in.readNBytes((int) effectiveLimit);
            if ((long) body.length > cap) {
                // The read stopped one byte past the cap: the real size of an
                // undeclared body is unknown, so never report the read limit
                // as the client's size.
                throw undeclaredPayloadTooLarge(cap);
            }
            if ((long) body.length > frameBound) {
                throw undeclaredAboveFrameBound(cap, frameBound);
            }
            return body;
        }
        if (contentLength > 0) {
            if (contentLength > frameBound) {
                // Refused before the allocation, as readBody refuses a declared
                // length above the built-in bound (the frame bound is that bound).
                throw declaredAboveFrameBound(contentLength, cap, frameBound);
            }
            // Known length, cap or not: readNBytes(int) stops at
            // contentLength bytes or EOF, so it never reads past the
            // declared length. It is not a single in-place allocation:
            // InputStream's implementation reads in chunks of up to 8 KiB
            // and copies them once into the result (the single-copy path,
            // encodeWithBody, avoids that for bodies within the SYNC gate).
            // The servlet container caps the stream at Content-Length, so a
            // well-formed request returns exactly contentLength bytes (a
            // short read yields a correctly-sized smaller array). readBody has
            // already refused a length above MAX_FRAME_BODY, so the
            // array always fits. With cap=0 and a length above
            // MAX_FIXED_BODY this is the documented unlimited read.
            if (contentLength <= EXACT_READ_GATE) {
                // Within the gate: one exactly-sized array read in place (no
                // chunk list, no final copy); a short read is trimmed to what
                // arrived, as readNBytes(int) would return it.
                byte[] body = new byte[(int) contentLength];
                int read = in.readNBytes(body, 0, body.length);
                return read == body.length ? body : Arrays.copyOf(body, read);
            }
            return in.readNBytes((int) contentLength);
        }
        // Unknown length (-1, or a Content-Length of 0 on a request that is
        // not provably bodyless — e.g. one that also carries
        // Transfer-Encoding) with NO soft cap: a buffered mode is the
        // WRONG path for an open-ended stream (it should have been routed
        // to BIDIRECTIONAL_STREAMING). Bound the read at MAX_FIXED_BODY
        // (64 MiB) instead of the ~2 GiB single-array ceiling, so a
        // (mis)configured resolver feeding a runaway chunked upload into a
        // buffered mode cannot grow the JVM heap toward OOM. Reading one
        // byte past the bound distinguishes "exactly at the bound" from
        // "over". Known-length bodies returned above (the documented `cap=0`
        // "unlimited" reads are exact too), so only an undeclared body is here.
        byte[] body = in.readNBytes(MAX_FIXED_BODY + 1);
        rejectAboveDefaultBufferedLimit(body.length);
        return body;
    }

    static void rejectAboveDefaultBufferedLimit(long bodyLength) {
        if (bodyLength > MAX_FIXED_BODY) {
            throw undeclaredAboveDefaultBufferedLimit();
        }
    }

    private static ResponseStatusException undeclaredAboveDefaultBufferedLimit() {
        return new ProxyRejection(
                CONTENT_TOO_LARGE,
                "buffered request body of unknown length exceeds the built-in " + MAX_FIXED_BODY
                        + "-byte bound (vespera.bridge.max-buffered-request-bytes=0; more than "
                        + MAX_FIXED_BODY + " bytes, length not declared)");
    }

    static ResponseStatusException undeclaredPayloadTooLarge(long capBytes) {
        return new ProxyRejection(
                CONTENT_TOO_LARGE,
                "buffered request body exceeds vespera.bridge.max-buffered-request-bytes="
                        + capBytes + " (more than " + capBytes + " bytes, length not declared)");
    }

    /**
     * {@code 413} for an undeclared body longer than the frame bound, which the
     * cap ({@code capBytes}, unlimited when {@code <= 0} or above the bound) does
     * not limit: names the built-in bound, never the cap as the limit.
     */
    static ResponseStatusException undeclaredAboveFrameBound(long capBytes, long frameBound) {
        return new ProxyRejection(
                CONTENT_TOO_LARGE,
                "buffered request body of unknown length exceeds the built-in " + frameBound
                        + "-byte single-array bound (vespera.bridge.max-buffered-request-bytes="
                        + capBytes + "; more than " + frameBound
                        + " bytes, length not declared); use BIDIRECTIONAL_STREAMING");
    }

    /**
     * {@code 413} for a declared length the single-array bound
     * ({@code frameBound}) cannot hold; names the built-in bound, never a
     * {@code max-buffered-request-bytes} value the user did not set.
     */
    static ResponseStatusException declaredAboveFrameBound(
            long actualBytes, long cap, long frameBound) {
        return new ProxyRejection(
                CONTENT_TOO_LARGE,
                "buffered request body reaches the built-in " + frameBound
                        + "-byte single-array bound (vespera.bridge.max-buffered-request-bytes="
                        + cap + "; actual " + actualBytes + " bytes); use BIDIRECTIONAL_STREAMING");
    }

    private static ResponseStatusException payloadTooLarge(long actualBytes, long capBytes) {
        return new ProxyRejection(
                CONTENT_TOO_LARGE,
                "buffered request body exceeds vespera.bridge.max-buffered-request-bytes="
                        + capBytes + " (actual " + actualBytes + " bytes)");
    }
}
