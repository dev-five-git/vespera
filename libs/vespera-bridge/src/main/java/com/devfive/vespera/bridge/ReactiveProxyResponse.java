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
    /** The applied Rust header (names and values), for {@link #discardRustOutput}. */
    private HeaderPolicy.ResponseHeaderAccumulator applied;
    /** Indices into {@link #applied} of forwarded entries that were not added; {@code null} when none. */
    private int[] notAdded;
    private int notAddedCount;
    /** Filter-set CORS values a Rust value replaced ({@code cors=rust}); {@code null} when none. */
    private HttpHeaders replaced;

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
     * {@link #discardRustOutput} can undo it exactly while the response is
     * uncommitted.
     */
    HeaderPolicy.ResponseHeaderAccumulator applyWireHeader(byte[] wire, int off, int len) {
        HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
        // This thread's reader (event loop, scheduler or streaming thread): it also
        // knows the application's own header names after the first response.
        acc.status = VesperaDirectBufferPool.currentThreadIsVirtual()
                ? WireHeaderReader.apply(wire, off, len, acc)
                : WireHeaderReader.applyPooled(BridgeThreadState.current(), wire, off, len, acc);
        applied = acc;
        notAdded = null;
        notAddedCount = 0;
        replaced = null;
        response.setStatusCode(HttpStatusCode.valueOf(acc.status));
        status = acc.status;
        for (int i = 0, n = acc.size(); i < n; i++) {
            String name = acc.name(i);
            if (forwarded(name, acc) && !addUpstreamHeader(acc, i)) {
                markNotAdded(i);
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

    /** Entry {@code index} of {@link #applied} was forwarded but left out (Spring owns that CORS header). */
    private void markNotAdded(int index) {
        if (notAdded == null) {
            notAdded = new int[4];
        } else if (notAddedCount == notAdded.length) {
            notAdded = Arrays.copyOf(notAdded, notAddedCount * 2);
        }
        notAdded[notAddedCount++] = index;
    }

    private boolean wasNotAdded(int index) {
        for (int i = 0; i < notAddedCount; i++) {
            if (notAdded[i] == index) {
                return true;
            }
        }
        return false;
    }

    /** Whether entry {@code index} of {@code acc} is a header {@code name} that went into the response. */
    private boolean added(HeaderPolicy.ResponseHeaderAccumulator acc, int index, String name) {
        String rustName = acc.name(index);
        return rustName.equalsIgnoreCase(name) && forwarded(rustName, acc) && !wasNotAdded(index);
    }

    /** Whether one of the first {@code count} entries of {@code acc} already put {@code name} there. */
    private boolean addedBefore(HeaderPolicy.ResponseHeaderAccumulator acc, int count, String name) {
        for (int i = 0; i < count; i++) {
            if (added(acc, i, name)) {
                return true;
            }
        }
        return false;
    }

    /**
     * Add entry {@code index} of the Rust response header, honouring the
     * request-id echo and CORS ownership. Returns whether the value went into
     * the response ({@code false}: Spring owns that CORS header and Rust's copy
     * is dropped).
     */
    private boolean addUpstreamHeader(HeaderPolicy.ResponseHeaderAccumulator acc, int index) {
        String name = acc.name(index);
        String value = acc.value(index);
        HttpHeaders headers = response.getHeaders();
        if (requestIdHeader != null && requestIdHeader.equalsIgnoreCase(name) && !upstreamRequestId) {
            // The first upstream request-id value replaces the pre-set echo.
            upstreamRequestId = true;
            headers.set(name, value);
            return true;
        }
        if (cors != null && name.regionMatches(true, 0, CORS_PREFIX, 0, CORS_PREFIX.length())
                && !addedBefore(acc, index, name) && headers.getFirst(name) != null) {
            // Spring (a CorsWebFilter, Spring Security cors()) or another filter
            // already set this header.
            if (cors == CorsHandling.SPRING) {
                return false; // Spring owns CORS: keep its value, drop Rust's.
            }
            // Rust owns CORS: its first value replaces. Keep what it replaces,
            // for a proxy error that has to put it back.
            if (replaced == null) {
                replaced = new HttpHeaders();
            }
            HttpHeaders kept = replaced;
            // Under the name the filter used (set() below stores Rust's spelling).
            headers.forEach((existing, values) -> {
                if (existing.equalsIgnoreCase(name)) {
                    kept.addAll(existing, new ArrayList<>(values));
                }
            });
            headers.set(name, value);
            return true;
        }
        headers.add(name, value);
        return true;
    }

    /**
     * Undo the applied Rust header on the still-uncommitted response, for a
     * proxy-written error: the headers are again what they were before it
     * (filter-set ones such as CORS, security headers and the request-id echo
     * survive; Rust's {@code Set-Cookie}, {@code Cache-Control}, ... are
     * dropped). Exact also when a Rust header shares its name with a header a
     * filter set: only the values Rust added are taken out again (one
     * occurrence each), and a filter's CORS value that a Rust value replaced
     * ({@code cors=rust}) is put back. Nothing is recorded for this beyond what
     * applying the header keeps anyway, so the common response pays nothing.
     */
    void discardRustOutput() {
        if (!headerApplied) {
            return;
        }
        HttpHeaders headers = response.getHeaders();
        HttpHeaders restored = withoutRust(headers);
        headers.clear();
        restored.forEach(headers::addAll);
        applied = null;
        notAdded = null;
        notAddedCount = 0;
        replaced = null;
        if (upstreamRequestId) {
            upstreamRequestId = false;
            applyDefaultRequestId();
        }
        headerApplied = false;
    }

    /** {@code headers} without what Rust wrote (see {@link #discardRustOutput}). */
    private HttpHeaders withoutRust(HttpHeaders headers) {
        HttpHeaders copy = new HttpHeaders();
        HeaderPolicy.ResponseHeaderAccumulator acc = applied;
        HttpHeaders replacedByRust = replaced;
        headers.forEach((name, values) -> {
            ArrayList<String> kept = new ArrayList<>(values);
            boolean fromRust = false;
            for (int i = 0, n = acc.size(); i < n; i++) {
                if (added(acc, i, name)) {
                    fromRust = true;
                    kept.remove(acc.value(i));
                }
            }
            if (fromRust && replacedByRust != null) {
                // Rust's first value replaced these: Rust's values go, these come
                // back (under the name they had).
                boolean[] restoredHere = {false};
                replacedByRust.forEach((original, replacedValues) -> {
                    if (original.equalsIgnoreCase(name)) {
                        copy.addAll(original, new ArrayList<>(replacedValues));
                        restoredHere[0] = true;
                    }
                });
                if (restoredHere[0]) {
                    return;
                }
            }
            if (!fromRust || !kept.isEmpty()) {
                copy.addAll(name, kept);
            }
        });
        return copy;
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
