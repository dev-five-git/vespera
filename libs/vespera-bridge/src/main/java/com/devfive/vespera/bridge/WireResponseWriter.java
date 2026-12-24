package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletResponse;
import org.springframework.core.io.InputStreamResource;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.InvalidMediaTypeException;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.Objects;

/**
 * Wire response → servlet / Spring response writer shared by every
 * {@link VesperaProxyController} dispatch mode (sync, direct, response
 * streaming, bidirectional streaming, async).
 *
 * <p>Owns three response-commit concerns so they stay identical across modes:
 *
 * <ul>
 *   <li>applying the wire header (status + filtered headers) through
 *       {@link HeaderPolicy.ResponseHeaderAccumulator};</li>
 *   <li>the body-permission gate (no body for {@code 1xx}/{@code 204}/{@code 205}/{@code 304}
 *       statuses or {@code HEAD} requests);</li>
 *   <li>the proxy-owned {@code Content-Length}: the exact body length written
 *       for buffered GET-like responses, and — for {@code HEAD} — the
 *       representation length the Rust side declared. axum answers {@code HEAD}
 *       with an <em>empty</em> body but the {@code content-length} of the
 *       GET-equivalent response, so the empty wire body must not be advertised
 *       as {@code Content-Length: 0}.</li>
 * </ul>
 *
 * <p>Package-private: an internal collaborator of the proxy controller, not
 * public API.
 */
final class WireResponseWriter {
    private WireResponseWriter() {}

    /** Sentinel for "do not set a Content-Length" (length unknown). */
    static final long NO_CONTENT_LENGTH = -1L;

    // ── Body-permission + Content-Length policy ───────────────────────────

    static boolean responseStatusPermitsBody(int status) {
        // 205 Reset Content: the server MUST NOT generate content (RFC 9110 15.3.6).
        return (status < 100 || status >= 200) && status != 204 && status != 205 && status != 304;
    }

    static boolean requestMethodPermitsBody(String method) {
        return method == null || !isHead(method);
    }

    static boolean responsePermitsBody(int status, String method) {
        return responseStatusPermitsBody(status) && requestMethodPermitsBody(method);
    }

    private static boolean isHead(String method) {
        return method != null && "HEAD".equalsIgnoreCase(method);
    }

    /**
     * The {@code Content-Length} a buffered (sync / direct / async) response
     * advertises, or {@link #NO_CONTENT_LENGTH} to leave it unset.
     *
     * <ul>
     *   <li>No-body status ({@code 1xx}/{@code 204}/{@code 205}/{@code 304}) → unset: a
     *       {@code 1xx}/{@code 204}/{@code 205} must not carry {@code Content-Length},
     *       and a {@code 304}'s would describe the selected representation,
     *       not the (empty) message body, so a synthesised {@code 0} is
     *       wrong for all of them (RFC 9110 §8.6).</li>
     *   <li>{@code HEAD} → the Rust-declared {@code content-length} (the
     *       GET-equivalent representation length axum computes) when present
     *       and valid; otherwise the wire body length if the handler produced
     *       one; otherwise unset (unknown length — never a misleading
     *       {@code 0}).</li>
     *   <li>Everything else → the exact body bytes written.</li>
     * </ul>
     */
    static long bufferedContentLength(
            int status, String method, long bodyLen, long declaredContentLength) {
        if (!responseStatusPermitsBody(status)) {
            return NO_CONTENT_LENGTH;
        }
        if (isHead(method)) {
            if (declaredContentLength >= 0) {
                return declaredContentLength;
            }
            return bodyLen > 0 ? bodyLen : NO_CONTENT_LENGTH;
        }
        return bodyLen;
    }

    // ── Header application ────────────────────────────────────────────────

    /**
     * Unified wire-header → servlet-response sink shared by every dispatch
     * mode's response-commit site (sync, direct, response-streaming header
     * callback). Builds a {@link HeaderPolicy.ResponseHeaderAccumulator} in
     * one pass — its {@code accept} captures every Connection-nominated
     * token (and the declared {@code content-length}) as a side-effect —
     * then applies the buffered headers through
     * {@link HeaderPolicy#addServletResponseHeaders}, which honours those
     * tokens and drops the proxy-owned {@code content-length}. The status is
     * set AFTER the whole header is parsed (apply() returns it, default 500).
     *
     * <p>{@code state} non-null (this platform thread's): the accumulator and
     * the reader come from its pool, so the caller must
     * {@link HeaderPolicy.ResponseHeaderAccumulator#giveBack} the result.
     */
    private static HeaderPolicy.ResponseHeaderAccumulator applyWireHeaderToResponse(
            byte[] wire, int off, int len, HttpServletResponse response, BridgeThreadState state) {
        HeaderPolicy.ResponseHeaderAccumulator acc = state != null
                ? HeaderPolicy.ResponseHeaderAccumulator.borrow(state)
                : new HeaderPolicy.ResponseHeaderAccumulator();
        acc.status = WireHeaderReader.applyPooled(state, wire, off, len, acc);
        return commitHeader(acc, response);
    }

    /** The same for a response in a buffer: the DIRECT path, whose heap fallback wraps an array. */
    private static HeaderPolicy.ResponseHeaderAccumulator applyWireHeaderToResponse(
            ByteBuffer wire, int off, int len, HttpServletResponse response, BridgeThreadState state) {
        if (wire.hasArray()) {
            return applyWireHeaderToResponse(wire.array(), wire.arrayOffset() + off, len, response, state);
        }
        if (state == null) {
            HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
            acc.status = WireHeaderReader.apply(wire, off, len, acc);
            return commitHeader(acc, response);
        }
        HeaderPolicy.ResponseHeaderAccumulator acc = HeaderPolicy.ResponseHeaderAccumulator.borrow(state);
        int end = off + len;
        if (end <= WireHeaderStringSupport.DIRECT_STRING_SCRATCH_MAX) {
            // One absolute bulk copy of the header JSON into this thread's
            // scratch, then the array reader: no per-byte bounds-checked
            // get(i), and each String is built straight from the scratch (one
            // copy instead of direct -> scratch -> String per value). Copied
            // to the same offsets, so parse errors report the same positions.
            byte[] scratch = state.acquireScratch(end, WireHeaderStringSupport.SCRATCH_FLOOR);
            try {
                wire.get(off, scratch, off, len);
                acc.status = WireHeaderReader.applyPooled(state, scratch, off, len, acc);
            } finally {
                state.releaseScratch(scratch, end, WireHeaderStringSupport.SCRATCH_FLOOR);
            }
        } else {
            acc.status = WireHeaderReader.apply(wire, off, len, acc);
        }
        return commitHeader(acc, response);
    }

    private static HeaderPolicy.ResponseHeaderAccumulator commitHeader(
            HeaderPolicy.ResponseHeaderAccumulator acc, HttpServletResponse response) {
        response.setStatus(acc.status);
        HeaderPolicy.addServletResponseHeaders(response, acc);
        if (acc.panicked) {
            ProxyServletResponse.markPanicked(response);
        }
        if (acc.handlerRan) {
            ProxyServletResponse.markHandlerRan(response);
        }
        return acc;
    }

    /**
     * Sibling of {@link #applyWireHeaderToResponse(byte[], int, int, HttpServletResponse, BridgeThreadState)}
     * that emits into a Spring {@link HttpHeaders} — used by
     * {@link #buildAsyncResponseEntityFromWire} on the ASYNC dispatch path, with
     * the same hop-by-hop / content-length / Connection-nominated filtering.
     */
    private static HeaderPolicy.ResponseHeaderAccumulator applyWireHeaderToHttpHeaders(
            byte[] wire, int off, int len, HttpHeaders httpHeaders) {
        HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
        acc.status = WireHeaderReader.apply(wire, off, len, acc);
        for (int i = 0, n = acc.size(); i < n; i++) {
            String name = acc.name(i);
            if (!HeaderPolicy.isHopByHopResponseHeader(name)
                    && !HeaderPolicy.isContentLengthHeader(name)
                    && !HeaderPolicy.isConnectionNominatedHeader(name, acc.connectionTokens)) {
                httpHeaders.add(name, acc.value(i));
            }
        }
        return acc;
    }

    private static void setServletContentLength(HttpServletResponse response, long length) {
        if (length >= 0) {
            response.setContentLengthLong(length);
        }
    }

    // ── Buffered (sync) ───────────────────────────────────────────────────

    /**
     * Write a complete wire response ({@code [u32 BE header_len | JSON
     * header | body]}) straight to the servlet response: status + headers
     * applied from the header region via the allocation-lean
     * {@link WireHeaderReader}, then the body region written directly from
     * {@code wire} with no {@code byte[]} slice copy.
     */
    static void writeWireResponse(byte[] wire, HttpServletResponse response)
            throws IOException {
        writeWireResponse(wire, response, null);
    }

    static void writeWireResponse(byte[] wire, HttpServletResponse response, String method)
            throws IOException {
        int headerLen = VesperaWireCodec.readHeaderLength(wire);
        BridgeThreadState state = BridgeThreadState.peekPlatform();
        HeaderPolicy.ResponseHeaderAccumulator acc =
                applyWireHeaderToResponse(wire, 4, headerLen, response, state);
        int bodyOff = 4 + headerLen;
        int bodyLen = wire.length - bodyOff;
        int status = acc.status;
        setServletContentLength(response, bufferedContentLength(
                status, method, bodyLen, acc.declaredContentLength()));
        if (state != null) {
            acc.giveBack(state);
        }
        if (responsePermitsBody(status, method) && bodyLen > 0) {
            response.getOutputStream().write(wire, bodyOff, bodyLen);
        }
    }

    // ── Direct buffer ─────────────────────────────────────────────────────

    /**
     * Read and validate the wire header length prefix against the actual
     * buffer length BEFORE {@link WireHeaderReader#apply} indexes into it, so
     * a malformed native length surfaces as {@link IllegalArgumentException}
     * rather than an {@link IndexOutOfBoundsException} mid-response.
     */
    static int readValidatedHeaderLen(ByteBuffer wire) {
        return VesperaWireCodec.readHeaderLength(wire);
    }

    static int applyDirectHeaderAndPositionBody(
            ByteBuffer wireResp, HttpServletResponse response) {
        return applyDirectHeaderAndPositionBody(wireResp, response, null);
    }

    static int applyDirectHeaderAndPositionBody(
            ByteBuffer wireResp, HttpServletResponse response, String method) {
        return applyDirectHeaderAndPositionBody(wireResp, response, method,
                wireResp.isDirect() && !VesperaDirectBufferPool.currentThreadIsVirtual()
                        ? BridgeThreadState.current() : null);
    }

    /**
     * Commit status + headers from the direct buffer, set the proxy-owned
     * {@code Content-Length}, position the buffer at the body region, and
     * return how many body bytes must be written (0 when the status or
     * method forbids a body). {@code state}: this thread's, already looked
     * up by the caller ({@code null} parses the buffer in place).
     */
    static int applyDirectHeaderAndPositionBody(
            ByteBuffer wireResp, HttpServletResponse response, String method, BridgeThreadState state) {
        int headerLen = readValidatedHeaderLen(wireResp);
        HeaderPolicy.ResponseHeaderAccumulator acc =
                applyWireHeaderToResponse(wireResp, 4, headerLen, response, state);
        int bodyOff = 4 + headerLen;
        int bodyLen = wireResp.limit() - bodyOff;
        int status = acc.status;
        setServletContentLength(response, bufferedContentLength(
                status, method, bodyLen, acc.declaredContentLength()));
        if (state != null) {
            acc.giveBack(state);
        }
        if (!responsePermitsBody(status, method)) {
            wireResp.position(wireResp.limit()); // nobody reads it
            return 0;
        }
        wireResp.position(bodyOff);
        return bodyLen;
    }

    // ── Streaming header callback ─────────────────────────────────────────

    /**
     * Apply a decoded wire header to {@link HttpServletResponse} — called
     * from streaming dispatch callbacks BEFORE the first body byte is
     * written, while the response is still uncommitted. Streaming GET-like
     * responses let the container frame the body (no {@code Content-Length});
     * a {@code HEAD} with a body-permitting status advertises the
     * Rust-declared representation length instead, since no body follows.
     * Returns whether body bytes may be written.
     */
    static boolean applyDecodedHeader(byte[] headerBytes,
                                      HttpServletResponse response,
                                      String method) {
        int headerLen = VesperaWireCodec.readHeaderLength(headerBytes);
        BridgeThreadState state = BridgeThreadState.peekPlatform();
        HeaderPolicy.ResponseHeaderAccumulator acc =
                applyWireHeaderToResponse(headerBytes, 4, headerLen, response, state);
        int status = acc.status;
        if (isHead(method) && responseStatusPermitsBody(status)) {
            setServletContentLength(response, acc.declaredContentLength());
        }
        if (state != null) {
            acc.giveBack(state);
        }
        return responsePermitsBody(status, method);
    }

    // ── Async (ResponseEntity) ────────────────────────────────────────────

    /**
     * The ASYNC response entity, built straight from the wire response:
     * status + headers via {@link WireHeaderReader} (no
     * {@code DecodedResponse} graph), and the body without copying it out of
     * the wire array: a non-empty body is an {@link InputStreamResource} over
     * a {@link ByteArrayInputStream} window of {@code wire}, which Spring's
     * {@code ResourceHttpMessageConverter} writes with one
     * {@code transferTo} call.  Exactly {@code InputStreamResource} (not a
     * subclass): Spring skips {@code Range} / {@code Accept-Ranges} handling
     * for that type, so the response matches SYNC / DIRECT.  {@code proxied}
     * (may be {@code null}) is flagged on a caught Rust panic and gets its
     * request id echoed unless the Rust response set that header itself.
     * Pure Java — run on the controller's async response executor, never the
     * native completion thread.
     */
    static ResponseEntity<?> buildAsyncResponseEntityFromWire(
            byte[] wire, String method, ProxyServletResponse proxied) {
        EntityHead head = entityHead(wire, method, proxied);
        // Spring parses the entity's Content-Type (MediaType.parseMediaType)
        // before any body advice runs, so a value it cannot parse (`json`)
        // would turn the response into a Spring 500, where SYNC / DIRECT pass
        // it through verbatim. Such a value leaves the entity and the advice
        // sets it on the servlet response directly. With a null `proxied`
        // (package-private callers only) no advice runs, so the value is dropped.
        boolean rawContentType = !parsableContentType(head.headers.getFirst(HttpHeaders.CONTENT_TYPE));
        if (!responseStatusPermitsBody(head.status.value())) {
            // No body object at all: a message converter would otherwise
            // add `Content-Length: 0` to a 1xx / 204 / 205 / 304. (No advice runs
            // without a body: an unparsable Content-Type of a bodiless
            // status is dropped.)
            return ResponseEntity.status(head.status)
                    .headers(rawContentType ? withoutContentType(head.headers) : head.headers).build();
        }
        boolean deferValidators = head.status.value() == 200
                && (isHead(method) || "GET".equalsIgnoreCase(method))
                && (head.headers.getFirst(HttpHeaders.ETAG) != null
                        || head.headers.getFirst(HttpHeaders.LAST_MODIFIED) != null);
        boolean defer = proxied != null && (deferValidators || rawContentType);
        if (proxied == null && rawContentType) {
            head = new EntityHead(head.status, withoutContentType(head.headers), head.bodyOff, head.bodyLen);
        }
        if (isHead(method) && !defer) {
            // HEAD never carries body bytes: no body object, so no message
            // converter can add `Content-Length: 0` when Rust declared no
            // length (SYNC / DIRECT leave it unset too — see
            // bufferedContentLength).
            return ResponseEntity.status(head.status).headers(head.headers).build();
        }
        Object body;
        if (head.bodyLen == 0) {
            // A fresh array when deferring: the validators are matched by identity.
            body = defer ? new byte[0] : VesperaWireCodec.EMPTY_BODY;
        } else {
            body = new InputStreamResource(new ByteArrayInputStream(wire, head.bodyOff, head.bodyLen));
        }
        HttpHeaders headers = head.headers;
        if (defer) {
            // Spring's HttpEntityMethodProcessor answers a 200 GET / HEAD entity
            // with 304 / 412 when the request's conditional headers match its
            // ETag / Last-Modified. The Rust handler owns conditional requests
            // (SYNC / DIRECT never apply Spring's check), so the validators
            // leave the entity and VesperaAsyncResponseBodyAdvice puts them
            // back after that check. (forEach / addAll: Spring 6.2 and 7 alike.)
            HttpHeaders kept = new HttpHeaders();
            HttpHeaders validators = new HttpHeaders();
            head.headers.forEach((name, values) -> {
                boolean validator = deferValidators && (HttpHeaders.ETAG.equalsIgnoreCase(name)
                        || HttpHeaders.LAST_MODIFIED.equalsIgnoreCase(name));
                boolean rawType = rawContentType && HttpHeaders.CONTENT_TYPE.equalsIgnoreCase(name);
                (validator || rawType ? validators : kept).addAll(name, values);
            });
            headers = kept;
            proxied.deferValidators(body, validators);
        }
        return ResponseEntity.status(head.status).headers(headers).body(body);
    }

    /**
     * A copy of {@code headers} without {@code Content-Type} (forEach / addAll:
     * {@code HttpHeaders.remove} differs between Spring 6.2 and 7).
     */
    static HttpHeaders withoutContentType(HttpHeaders headers) {
        HttpHeaders kept = new HttpHeaders();
        headers.forEach((name, values) -> {
            if (!HttpHeaders.CONTENT_TYPE.equalsIgnoreCase(name)) {
                kept.addAll(name, values);
            }
        });
        return kept;
    }

    /** Whether Spring can parse {@code contentType} ({@code null}: absent, nothing to parse). */
    static boolean parsableContentType(String contentType) {
        if (contentType == null) {
            return true;
        }
        try {
            MediaType.parseMediaType(contentType);
            return true;
        } catch (InvalidMediaTypeException unparsable) {
            return false;
        }
    }

    private record EntityHead(HttpStatusCode status, HttpHeaders headers, int bodyOff, int bodyLen) {}

    private static EntityHead entityHead(byte[] wire, String method, ProxyServletResponse proxied) {
        int headerLen = VesperaWireCodec.readHeaderLength(wire);
        HttpHeaders httpHeaders = new HttpHeaders();
        HeaderPolicy.ResponseHeaderAccumulator acc =
                applyWireHeaderToHttpHeaders(wire, 4, headerLen, httpHeaders);
        HttpStatusCode status = HttpStatusCode.valueOf(acc.status);
        int bodyOff = 4 + headerLen;
        int bodyLen = wire.length - bodyOff;
        int bytesToExpose = responsePermitsBody(acc.status, method) ? bodyLen : 0;
        long contentLength = bufferedContentLength(
                acc.status, method, bodyLen, acc.declaredContentLength());
        if (contentLength >= 0) {
            httpHeaders.setContentLength(contentLength);
        }
        if (proxied != null) {
            if (acc.panicked) {
                proxied.markPanicked();
            }
            if (acc.handlerRan) {
                proxied.markHandlerRan();
            }
            String idHeader = proxied.requestIdHeader();
            if (idHeader != null && httpHeaders.getFirst(idHeader) == null) {
                httpHeaders.set(idHeader, proxied.requestId());
            }
            httpHeaders = proxied.dedupeCorsHeaders(httpHeaders);
        }
        return new EntityHead(status, httpHeaders, bodyOff, bytesToExpose);
    }

    // ── Output adapters ───────────────────────────────────────────────────

    /** Drops body writes once the committed status/method forbids a body. */
    static final class BodyPermittingOutputStream extends OutputStream {
        private final OutputStream delegate;
        private final String method;
        private boolean permitsBody = true;

        BodyPermittingOutputStream(OutputStream delegate, String method) {
            this.delegate = Objects.requireNonNull(delegate, "delegate");
            this.method = method;
        }

        void applyPermitsBody(boolean permitsBody) {
            this.permitsBody = permitsBody && requestMethodPermitsBody(method);
        }

        @Override
        public void write(int b) throws IOException {
            if (permitsBody) {
                delegate.write(b);
            }
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (permitsBody) {
                delegate.write(b, off, len);
            }
        }

        @Override
        public void flush() throws IOException {
            delegate.flush();
        }
    }
}
