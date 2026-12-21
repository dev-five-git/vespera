package com.devfive.vespera.bridge;

import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ServerHttpResponse;
import reactor.core.publisher.Mono;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Locale;

/**
 * The WebFlux response side of {@link VesperaReactiveProxyHandler} — the
 * reactive twin of {@link ProxyServletResponse} + {@link WireResponseWriter}:
 * applies a Rust wire response header (status, {@link HeaderPolicy}-filtered
 * headers, proxy-owned {@code Content-Length}), echoes the request id unless
 * Rust set that header, de-duplicates {@code Access-Control-*} headers per
 * {@link CorsHandling}, remembers a caught Rust panic, and writes the
 * proxy's own plain-text errors ({@link ProxyErrors} shape).
 *
 * <p>Only {@link HttpHeaders} methods present in Spring Framework 6.2 and 7
 * are used ({@code getFirst} / {@code set} / {@code add} / {@code addAll} /
 * {@code clear} / {@code forEach} / {@code setContentLength}), all declared
 * directly on {@code HttpHeaders} in both lines (Framework 7 drops the
 * {@code MultiValueMap} supertype). Package-private: an internal collaborator
 * of the reactive proxy.
 */
final class ReactiveProxyResponse {
    private static final String CORS_PREFIX = "access-control-";

    final ServerHttpResponse response;
    private final String requestIdHeader;
    private final String requestId;
    private final CorsHandling cors;
    /** Lower-case names of headers taken from the Rust response (allocated with the first one). */
    private String[] written;
    private int writtenCount;
    private boolean upstreamRequestId;
    /** Status the proxy set (Rust's or its own), for observers. */
    private volatile int status = 200;
    private volatile boolean panicked;
    /** The exchange a {@code handler_ran} flag is reported to ({@code null} in tests). */
    ProxyExchange exchange;
    /** Whether a Rust wire header was applied (the response is Rust's from then on). */
    private volatile boolean headerApplied;
    /** Set once a body buffer reached the response writer: the response is committed from then on. */
    private volatile boolean bodyEmitted;
    /** Headers as they were before a streamed Rust header was applied ({@link #discardRustOutput}). */
    private HttpHeaders beforeRust;

    ReactiveProxyResponse(ServerHttpResponse response, String requestIdHeader, String requestId,
            CorsHandling cors) {
        this.response = response;
        this.requestIdHeader = requestId == null ? null : requestIdHeader;
        this.requestId = requestId;
        this.cors = cors;
    }

    int status() {
        return status;
    }

    boolean panicked() {
        return panicked;
    }

    boolean headerApplied() {
        return headerApplied;
    }

    /** Records that a body buffer was handed to the response writer (before any later failure). */
    void markBodyEmitted() {
        bodyEmitted = true;
    }

    boolean bodyEmitted() {
        return bodyEmitted;
    }

    /** Flag the response as a caught Rust panic (a streamed body that panicked after its header). */
    void markPanicked() {
        panicked = true;
    }

    /** Pre-set the request-id echo; Rust's own value (if any) replaces it later. */
    void applyDefaultRequestId() {
        if (requestIdHeader != null && !upstreamRequestId) {
            response.getHeaders().set(requestIdHeader, requestId);
        }
    }

    /**
     * Apply the wire header at {@code wire[off, off+len)}: status and filtered
     * headers. Returns the accumulator (status, declared content length).
     */
    HeaderPolicy.ResponseHeaderAccumulator applyWireHeader(byte[] wire, int off, int len) {
        return applyWireHeader(wire, off, len, false);
    }

    /**
     * {@link #applyWireHeader(byte[], int, int)}; {@code resettable} makes
     * {@link #discardRustOutput} restore the headers exactly as they were (a
     * streamed body can still fail before the commit). The full snapshot is
     * only taken when a Rust header would land on a name the response already
     * carries (a filter's {@code Cache-Control}, a CORS header, ...): otherwise
     * the headers before Rust are exactly the current ones minus the names
     * Rust wrote, which is what the discard drops — no copy per stream.
     */
    HeaderPolicy.ResponseHeaderAccumulator applyWireHeader(byte[] wire, int off, int len,
            boolean resettable) {
        HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
        acc.status = WireHeaderReader.apply(wire, off, len, acc);
        if (resettable) {
            beforeRust = landsOnExistingHeader(acc) ? copy(response.getHeaders(), null, 0) : null;
        }
        response.setStatusCode(HttpStatusCode.valueOf(acc.status));
        status = acc.status;
        for (int i = 0, n = acc.size(); i < n; i++) {
            String name = acc.name(i);
            if (forwarded(name, acc)) {
                addUpstreamHeader(name, acc.value(i));
            }
        }
        if (acc.panicked) {
            panicked = true;
        }
        if (acc.handlerRan && exchange != null) {
            exchange.handlerRan = true;
        }
        headerApplied = true;
        return acc;
    }

    /** Whether the Rust header {@code name} reaches the response (not hop-by-hop / proxy-owned). */
    private static boolean forwarded(String name, HeaderPolicy.ResponseHeaderAccumulator acc) {
        return !HeaderPolicy.isHopByHopResponseHeader(name)
                && !HeaderPolicy.isContentLengthHeader(name)
                && !HeaderPolicy.isConnectionNominatedHeader(name, acc.connectionTokens);
    }

    /**
     * Whether a forwarded Rust header names a header the response already has
     * (raw lines, so even a {@code null}-valued one counts). The request-id
     * echo is not counted: the discard re-applies it.
     */
    private boolean landsOnExistingHeader(HeaderPolicy.ResponseHeaderAccumulator acc) {
        HttpHeaders headers = response.getHeaders();
        for (int i = 0, n = acc.size(); i < n; i++) {
            String name = acc.name(i);
            if (forwarded(name, acc)
                    && (requestIdHeader == null || !requestIdHeader.equalsIgnoreCase(name))
                    && !ReactiveHeaderLines.get(headers, name).isEmpty()) {
                return true;
            }
        }
        return false;
    }

    /** Add one Rust response header, honouring the request-id echo and CORS ownership. */
    void addUpstreamHeader(String name, String value) {
        HttpHeaders headers = response.getHeaders();
        String lower = name.toLowerCase(Locale.ROOT);
        if (requestIdHeader != null && requestIdHeader.equalsIgnoreCase(name) && !upstreamRequestId) {
            // The first upstream request-id value replaces the pre-set echo.
            upstreamRequestId = true;
            headers.set(name, value);
            markWritten(lower);
            return;
        }
        if (cors != null && lower.startsWith(CORS_PREFIX)
                && !wasWritten(lower) && headers.getFirst(name) != null) {
            // Spring (a CorsWebFilter, Spring Security cors()) or another filter
            // already set this header.
            if (cors == CorsHandling.SPRING) {
                return; // Spring owns CORS: keep its value, drop Rust's.
            }
            headers.set(name, value); // Rust owns CORS: its first value replaces.
            markWritten(lower);
            return;
        }
        headers.add(name, value);
        markWritten(lower);
    }

    /** Whether Rust already wrote the lower-case header {@code lower}. */
    private boolean wasWritten(String lower) {
        String[] names = written;
        for (int i = 0; i < writtenCount; i++) {
            if (names[i].equals(lower)) {
                return true;
            }
        }
        return false;
    }

    /** Remember that Rust wrote {@code lower} (once per name). */
    private void markWritten(String lower) {
        if (wasWritten(lower)) {
            return;
        }
        if (written == null) {
            written = new String[8];
        } else if (writtenCount == written.length) {
            written = Arrays.copyOf(written, writtenCount * 2);
        }
        written[writtenCount++] = lower;
    }

    /**
     * Undo the applied Rust header on the still-uncommitted response, for a
     * proxy-written error: restore the headers from before it (filter-set
     * ones such as CORS, security headers and the request-id echo survive;
     * Rust's {@code Set-Cookie}, {@code Cache-Control}, ... are dropped).
     * Without a snapshot, the headers Rust wrote are removed by name.
     */
    void discardRustOutput() {
        if (!headerApplied) {
            return;
        }
        HttpHeaders headers = response.getHeaders();
        HttpHeaders restored = beforeRust != null ? beforeRust : copy(headers, written, writtenCount);
        headers.clear();
        restored.forEach(headers::addAll);
        beforeRust = null;
        written = null;
        writtenCount = 0;
        if (upstreamRequestId) {
            upstreamRequestId = false;
            applyDefaultRequestId();
        }
        headerApplied = false;
    }

    /** A copy of {@code headers}, minus the lower-case names {@code skip[0, skipCount)}. */
    private static HttpHeaders copy(HttpHeaders headers, String[] skip, int skipCount) {
        HttpHeaders copy = new HttpHeaders();
        headers.forEach((name, values) -> {
            if (skipCount == 0 || !contains(skip, skipCount, name.toLowerCase(Locale.ROOT))) {
                copy.addAll(name, new ArrayList<>(values));
            }
        });
        return copy;
    }

    private static boolean contains(String[] names, int count, String lower) {
        for (int i = 0; i < count; i++) {
            if (names[i].equals(lower)) {
                return true;
            }
        }
        return false;
    }

    /** Set the proxy-owned {@code Content-Length} ({@code < 0} = leave unset). */
    void setContentLength(long length) {
        if (length >= 0) {
            response.getHeaders().setContentLength(length);
        }
    }

    /** Write {@code wire[off, off+len)} as the whole body (no copy), or just complete when empty. */
    Mono<Void> writeBody(byte[] wire, int off, int len) {
        if (len <= 0) {
            return response.setComplete();
        }
        DataBuffer buffer = response.bufferFactory().wrap(ByteBuffer.wrap(wire, off, len));
        return response.writeWith(Mono.just(buffer));
    }

    /**
     * Write a proxy-side error ({@link ProxyErrors} shape: status +
     * {@code text/plain; charset=utf-8} message). The caller checks that the
     * response is not committed yet.
     */
    Mono<Void> writeError(int errorStatus, String message) {
        byte[] body = (message == null ? "" : message).getBytes(StandardCharsets.UTF_8);
        status = errorStatus;
        response.setStatusCode(HttpStatusCode.valueOf(errorStatus));
        HttpHeaders headers = response.getHeaders();
        headers.set(HttpHeaders.CONTENT_TYPE, ProxyErrors.CONTENT_TYPE);
        headers.setContentLength(body.length);
        return response.writeWith(Mono.just(response.bufferFactory().wrap(body)));
    }
}
