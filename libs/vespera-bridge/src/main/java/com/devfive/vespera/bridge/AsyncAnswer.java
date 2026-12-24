package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.InvalidMediaTypeException;
import org.springframework.http.MediaType;
import org.springframework.http.ResponseEntity;

/**
 * The result of an {@code ASYNC} request as {@link VesperaAsyncResponseBodyAdvice}
 * writes it during the async dispatch: Rust's wire response, or the proxy's own
 * error, through the same servlet calls as every other mode.
 *
 * <p>To Spring it is an entity with a status, a {@code Content-Type} and an
 * empty body. The other headers stay out of its hands on purpose: Spring 7.1
 * puts the headers of an entity over the ones the response already has, so a
 * Rust {@code set-cookie} would delete the session or CSRF cookie a filter set.
 *
 * <p>It is built on the async response executor, so a malformed wire response
 * fails there and becomes the proxy's {@code 500}. The servlet response is not
 * touched before the async dispatch: until then the request thread may still be
 * in the filters' code behind {@code chain.doFilter}.
 */
final class AsyncAnswer extends ResponseEntity<byte[]> {

    /**
     * The type Spring is given when Rust sent none it can use. Without one it
     * would choose from the request's {@code Accept}, and answer {@code 406}
     * when it cannot parse that. Never sent (see {@link #typeStandsIn}).
     */
    private static final String STAND_IN_TYPE = "application/octet-stream";

    private final byte[] wire;
    private final int bodyOff;
    private final String method;
    private final HeaderPolicy.ResponseHeaderAccumulator head;
    /** The text of a proxy error; {@code null} for a Rust answer. */
    private final String error;
    private final HttpHeaders forSpring = new HttpHeaders();
    /** Whether {@link #getHeaders()} carries {@link #STAND_IN_TYPE}, which must not reach the client. */
    final boolean typeStandsIn;
    /** Whether that is because Spring cannot use the {@code Content-Type} Rust did send. */
    final boolean typeRefused;

    private AsyncAnswer(int status, byte[] wire, int bodyOff, String method,
            HeaderPolicy.ResponseHeaderAccumulator head, String error, String contentType) {
        super(VesperaWireCodec.EMPTY_BODY, HttpStatusCode.valueOf(status));
        this.wire = wire;
        this.bodyOff = bodyOff;
        this.method = method;
        this.head = head;
        this.error = error;
        this.typeStandsIn = !usable(contentType);
        this.typeRefused = typeStandsIn && contentType != null;
        forSpring.set(HttpHeaders.CONTENT_TYPE, typeStandsIn ? STAND_IN_TYPE : contentType);
    }

    /**
     * Rust's answer; {@code proxied} learns what its metadata says about the
     * handler (a panic, a lost response).
     */
    static AsyncAnswer rust(byte[] wire, String method, ProxyServletResponse proxied) {
        int headerLen = VesperaWireCodec.readHeaderLength(wire);
        HeaderPolicy.ResponseHeaderAccumulator head = new HeaderPolicy.ResponseHeaderAccumulator();
        head.status = WireHeaderReader.apply(wire, 4, headerLen, head);
        if (head.panicked) {
            proxied.markPanicked();
        }
        if (head.handlerRan) {
            proxied.markHandlerRan();
        }
        return new AsyncAnswer(head.status, wire, 4 + headerLen, method, head, null, contentTypeOf(head));
    }

    /** One of the proxy's own errors ({@link ProxyErrors#entity}). */
    static AsyncAnswer error(ResponseEntity<byte[]> error) {
        return new AsyncAnswer(error.getStatusCode().value(), null, 0, null, null,
                new String(error.getBody(), StandardCharsets.UTF_8), ProxyErrors.CONTENT_TYPE);
    }

    /** Rust's {@code Content-Type}, or {@code null}. */
    private static String contentTypeOf(HeaderPolicy.ResponseHeaderAccumulator head) {
        String type = null;
        for (int i = 0, n = head.size(); i < n; i++) {
            if (head.name(i).equalsIgnoreCase(HttpHeaders.CONTENT_TYPE)) {
                // The last one wins, as in the container.
                type = head.value(i);
            }
        }
        return type;
    }

    /** Whether Spring can parse {@code type} as a concrete type. */
    private static boolean usable(String type) {
        try {
            return type != null && MediaType.parseMediaType(type).isConcrete();
        } catch (InvalidMediaTypeException unparsable) {
            return false;
        }
    }

    @Override
    public HttpHeaders getHeaders() {
        return forSpring;
    }

    /** Write the answer (its status is set already) as {@code SYNC} does. */
    void writeTo(ProxyServletResponse response) throws IOException {
        response.applyDefaultRequestId();
        int status = getStatusCode().value();
        if (error != null) {
            ProxyErrors.write(response, status, error);
            return;
        }
        HeaderPolicy.addServletResponseHeaders(response, head);
        int bodyLen = wire.length - bodyOff;
        long contentLength = WireResponseWriter.bufferedContentLength(
                status, method, bodyLen, head.declaredContentLength());
        if (contentLength >= 0) {
            response.setContentLengthLong(contentLength);
        }
        if (bodyLen > 0 && WireResponseWriter.responsePermitsBody(status, method)) {
            response.getOutputStream().write(wire, bodyOff, bodyLen);
        }
    }
}
