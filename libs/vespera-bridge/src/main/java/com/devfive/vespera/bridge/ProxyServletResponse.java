package com.devfive.vespera.bridge;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;
import org.springframework.http.HttpHeaders;
import org.springframework.web.context.request.async.AsyncRequestNotUsableException;
import org.springframework.web.context.request.async.DeferredResult;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeSet;

/**
 * Per-request response wrapper of {@link VesperaProxyController}:
 *
 * <ul>
 *   <li>pre-sets the resolved request id ({@link #applyDefaultRequestId()})
 *       and lets the first request-id header the Rust response carries
 *       <em>replace</em> it instead of duplicating it;</li>
 *   <li>records whether the wire response metadata flagged a caught Rust
 *       panic ({@code "panicked":"true"}) or a lost response of a handler
 *       that ran ({@code "handler_ran":"true"}, reported to the
 *       {@link ProxyExchange} it is attached to);</li>
 *   <li>remembers which headers the proxy wrote, so a proxy error
 *       ({@link #resetProxyOutput()}) drops only those and keeps the headers
 *       servlet filters set before the proxy ran (CORS, security headers,
 *       cookies);</li>
 *   <li>de-duplicates {@code Access-Control-*} response headers against the
 *       ones Spring already set ({@link CorsHandling}): with {@code RUST} the
 *       Rust value replaces Spring's, with {@code SPRING} the Rust value is
 *       dropped when Spring set that header.</li>
 * </ul>
 *
 * <p>Package-private: an internal collaborator of the proxy controller.
 */
final class ProxyServletResponse extends HttpServletResponseWrapper {
    private static final String CORS_PREFIX = "access-control-";

    private final String requestIdHeader;
    private final String requestId;
    private final CorsHandling cors;
    private boolean defaultApplied;
    private boolean upstreamRequestId;
    private boolean panicked;
    /** The exchange a {@code handler_ran} flag is reported to ({@code null} in tests). */
    ProxyExchange exchange;
    /**
     * Headers the proxy wrote: {@code writtenNames[i]} / {@code writtenValues[i]}
     * for {@code i < writtenCount}. Lazily created, or adopted from the
     * response-header accumulator ({@link #adoptWrittenStorage}) so the Rust
     * headers are not copied a second time.
     */
    private String[] writtenNames;
    private String[] writtenValues;
    private int writtenCount;
    /**
     * The pooled accumulator whose arrays {@link #adoptWrittenStorage} took,
     * so {@link #returnWrittenStorage()} can hand them back when the request
     * ends; {@code null} when the arrays are this response's own.
     */
    private HeaderPolicy.ResponseHeaderAccumulator lender;
    /**
     * Set by {@link VesperaProxyHandlerAdapter}'s entry point: the wrapped
     * response is the container's own (not Spring's lifecycle wrapper), so
     * this wrapper reports I/O failures the way that wrapper would (see
     * {@link ProxyOutputStream}).
     */
    boolean rawResponse;
    /**
     * The container may compress responses ({@link #rawResponse} only): a
     * direct body larger than the response buffer takes the scratch copy
     * (see {@link #writeDirectBody}).
     */
    boolean containerMayCompress;
    private ProxyOutputStream stream;
    /** A write / flush failed ({@link #rawResponse} only): the response is unusable. */
    private boolean ioFailed;
    /** Created by the first use of {@link #rare()}: {@code null} for almost every request. */
    private Rare rare;

    /** State only an {@code ASYNC} request has, or one whose Rust header replaced a filter's. */
    private static final class Rare {
        /**
         * Values of filter-set headers a Rust value replaced ({@code Access-Control-*}
         * with {@code cors=rust}, {@link #defaults}), restored by {@link #resetProxyOutput()}.
         * Lazily created.
         */
        Map<String, List<String>> replaced;
        /**
         * Set once the ASYNC request ended (timeout, error, completion). Guarded by
         * the wrapper's own monitor (it is created per request by the proxy and
         * nothing else locks it), against the ASYNC executor's header writes.
         */
        boolean asyncClosed;
        /** What answers the ASYNC request. */
        DeferredResult<?> asyncResult;
        /** Whether {@link VesperaAsyncResponseBodyAdvice} writes the answer (an {@link AsyncAnswer}). */
        boolean adviceWrites;
        /** The {@code Content-Type} the response had before the ASYNC request started. */
        String filterContentType;
        /** Names of the headers the response had before the ASYNC request started. */
        Set<String> filterHeaders;
        /**
         * Of the response of an async dispatch: names of the headers written since the request
         * started, by code that found none (Spring Security's defaults, the {@code Allow} of
         * {@code FrameworkServlet}). In every other mode Rust's are there by then and it writes
         * none, so here Rust's replace them.
         */
        Set<String> defaults;
        /** Written by the async response executor, read by the async dispatch thread. */
        volatile DeferredValidators deferredValidators;
    }

    private synchronized Rare rare() {
        if (rare == null) {
            rare = new Rare();
        }
        return rare;
    }

    /**
     * @param requestIdHeader header carrying the request id, or {@code null} when disabled
     * @param requestId       resolved request id, or {@code null} when disabled
     */
    ProxyServletResponse(HttpServletResponse response, String requestIdHeader, String requestId) {
        this(response, requestIdHeader, requestId, null);
    }

    /** @param cors CORS header de-duplication mode, or {@code null} for none */
    ProxyServletResponse(HttpServletResponse response, String requestIdHeader, String requestId,
            CorsHandling cors) {
        super(response);
        this.requestIdHeader = requestId == null ? null : requestIdHeader;
        this.requestId = requestId;
        this.cors = cors;
    }

    @Override
    public ServletOutputStream getOutputStream() throws IOException {
        if (!rawResponse) {
            return super.getOutputStream();
        }
        ProxyOutputStream out = stream;
        if (out == null) {
            out = stream = new ProxyOutputStream(containerStream(), this);
        } else {
            requireUsable();
        }
        return out;
    }

    /** The container's own stream ({@link #rawResponse} only). */
    private ServletOutputStream containerStream() throws IOException {
        requireUsable();
        try {
            return super.getOutputStream();
        } catch (IOException failure) {
            throw unusable(failure, "Failed to get ServletResponseOutput");
        }
    }

    /**
     * Write a DIRECT response body: straight to the container's stream, which
     * takes the direct buffer itself on Servlet 6.1
     * ({@link ServletByteBufferWrite}; Spring's lifecycle stream would not
     * forward it), with the failures {@link ProxyOutputStream} reports.
     *
     * <p>A body larger than the response buffer is copied through the scratch
     * when the container may compress. Tomcat copies a body that fits its
     * (empty) response buffer into that heap buffer, but passes a larger one
     * to its output filters as direct slices of the caller's buffer, and its
     * {@code GzipOutputFilter} allocates a {@code byte[]} per slice that has no
     * backing array: about the whole body in garbage per response. The
     * scratch copy hands the filters heap arrays and allocates nothing.
     */
    void writeDirectBody(ByteBuffer body, BridgeThreadState state) throws IOException {
        if (!rawResponse) {
            DirectBodyCopy.writeDirectBody(body, super.getOutputStream(), state);
            return;
        }
        ServletOutputStream container = containerStream();
        try {
            if (containerMayCompress && !body.hasArray() && body.remaining() > getBufferSize()) {
                DirectBodyCopy.writeThroughScratch(body, container, state);
            } else {
                DirectBodyCopy.writeDirectBody(body, container, state);
            }
        } catch (IOException failure) {
            throw unusable(failure, "ServletOutputStream failed to write");
        }
    }

    @Override
    public void flushBuffer() throws IOException {
        if (!rawResponse) {
            super.flushBuffer();
            return;
        }
        requireUsable();
        try {
            super.flushBuffer();
        } catch (IOException failure) {
            throw unusable(failure, "ServletResponse failed to flushBuffer");
        }
    }

    /** Spring's lifecycle wrapper refuses a response after an I/O failure; so does this one. */
    void requireUsable() throws AsyncRequestNotUsableException {
        if (ioFailed) {
            throw new AsyncRequestNotUsableException("Response not usable after response errors.");
        }
    }

    /** Record an I/O failure and return it as Spring's lifecycle wrapper reports it. */
    AsyncRequestNotUsableException unusable(IOException failure, String what) {
        ioFailed = true;
        return new AsyncRequestNotUsableException(what + ": " + failure.getMessage(), failure);
    }

    /**
     * Send {@code Connection: close}. Not recorded as a header of the Rust
     * response, so a proxy error written afterwards ({@link #resetProxyOutput()})
     * keeps it.
     */
    void closeConnection() {
        super.setHeader("Connection", "close");
    }

    /** Echo the resolved request id unless the Rust response sets its own. */
    void applyDefaultRequestId() {
        if (requestIdHeader != null && !upstreamRequestId) {
            super.setHeader(requestIdHeader, requestId);
            defaultApplied = true;
        }
    }

    String requestIdHeader() {
        return requestIdHeader;
    }

    String requestId() {
        return requestId;
    }

    @Override
    public void addHeader(String name, String value) {
        if (claimsRequestId(name)) {
            super.setHeader(name, value);
            return;
        }
        switch (corsAction(name)) {
            case DROP -> {
                return;
            }
            case REPLACE -> {
                rememberReplaced(name);
                super.setHeader(name, value);
            }
            default -> super.addHeader(name, value);
        }
        remember(name, value);
    }

    @Override
    public void setHeader(String name, String value) {
        claimsRequestId(name);
        CorsAction action = corsAction(name);
        if (action == CorsAction.DROP) {
            return;
        }
        if (action == CorsAction.REPLACE) {
            rememberReplaced(name);
        }
        super.setHeader(name, value);
        remember(name, value);
    }

    /** Keep the current (filter-set) values of {@code name} before a Rust value replaces them. */
    private void rememberReplaced(String name) {
        Collection<String> current = super.getHeaders(name);
        if (current == null || current.isEmpty()) {
            return;
        }
        Rare state = rare();
        if (state.replaced == null) {
            state.replaced = new LinkedHashMap<>();
        }
        state.replaced.putIfAbsent(name, new ArrayList<>(current));
    }

    private enum CorsAction { ADD, REPLACE, DROP }

    /**
     * What to do with an upstream (Rust) header that is an {@code Access-Control-*}
     * one or has a default ({@link Rare#defaults}): decided on its first write,
     * by whether the response already carries that header from someone else
     * (Spring's CORS processing or a filter).
     */
    private CorsAction corsAction(String name) {
        if (rare != null && rare.defaults != null && name != null && rare.defaults.contains(name)) {
            return wrote(name) ? CorsAction.ADD : CorsAction.REPLACE;
        }
        if (cors == null || name == null || !name.regionMatches(true, 0, CORS_PREFIX, 0, CORS_PREFIX.length())) {
            return CorsAction.ADD;
        }
        boolean ours = wrote(name);
        if (cors == CorsHandling.SPRING) {
            // Spring owns CORS: keep its header, drop Rust's copy.
            return !ours && super.containsHeader(name) ? CorsAction.DROP : CorsAction.ADD;
        }
        // Rust owns CORS: its first value replaces a Spring/filter-set one.
        return !ours && super.containsHeader(name) ? CorsAction.REPLACE : CorsAction.ADD;
    }

    /**
     * ETag / Last-Modified of an ASYNC {@code 200} {@code GET} / {@code HEAD}
     * entity, held back so Spring's {@code HttpEntityMethodProcessor} does not
     * evaluate the request's conditional headers ({@code If-None-Match} →
     * {@code 304}) on a Rust response; {@link VesperaAsyncResponseBodyAdvice}
     * restores them for the entity whose body is {@code body}.
     */
    record DeferredValidators(Object body, HttpHeaders headers) {}

    void deferValidators(Object body, HttpHeaders validators) {
        rare().deferredValidators = new DeferredValidators(body, validators);
    }

    /** The validators deferred for the entity whose body is {@code body} (identity), or {@code null}. */
    HttpHeaders takeDeferredValidators(Object body) {
        Rare state = rare;
        DeferredValidators deferred = state == null ? null : state.deferredValidators;
        if (deferred == null || deferred.body() != body) {
            return null;
        }
        state.deferredValidators = null;
        return deferred.headers();
    }

    /**
     * The request is dispatched {@code ASYNC} (on its own thread, before the
     * native call); {@code adviceWrites}: {@link VesperaAsyncResponseBodyAdvice}
     * writes its answer.
     */
    void startAsync(boolean adviceWrites) {
        Rare state = rare();
        state.adviceWrites = adviceWrites;
        state.filterContentType = getContentType();
        state.filterHeaders = headerNames((HttpServletResponse) getResponse());
    }

    private static Set<String> headerNames(HttpServletResponse response) {
        Set<String> names = new TreeSet<>(String.CASE_INSENSITIVE_ORDER);
        names.addAll(response.getHeaderNames());
        return names;
    }

    /** {@code result} answers this request. */
    void answeredBy(DeferredResult<?> result) {
        rare().asyncResult = result;
    }

    boolean adviceWrites() {
        return rare != null && rare.adviceWrites;
    }

    /** The answer the advice writes: the result that won, or {@code null} when Spring's entity is complete. */
    AsyncAnswer asyncAnswer() {
        Rare state = rare;
        return state != null && state.asyncResult != null
                && state.asyncResult.getResult() instanceof AsyncAnswer answer ? answer : null;
    }

    String filterContentType() {
        return rare == null ? null : rare.filterContentType;
    }

    /** This request's wrapper for the response of its async dispatch. */
    ProxyServletResponse forDispatch(HttpServletResponse dispatched) {
        ProxyServletResponse response = new ProxyServletResponse(dispatched, requestIdHeader, requestId, cors);
        Set<String> since = headerNames(dispatched);
        since.removeAll(rare().filterHeaders);
        // These two add up whoever writes them, and when.
        since.remove(HttpHeaders.SET_COOKIE);
        since.remove(HttpHeaders.VARY);
        // CORS headers have an owner (corsAction).
        since.removeIf(name -> name.regionMatches(true, 0, CORS_PREFIX, 0, CORS_PREFIX.length()));
        if (!since.isEmpty()) {
            response.rare().defaults = since;
        }
        return response;
    }

    /**
     * Apply the same {@code Access-Control-*} de-duplication to the headers
     * of an ASYNC {@code ResponseEntity} (written by Spring after the async
     * dispatch, so the wrapper never sees them) and return the headers to
     * use: with {@code SPRING}, Rust's values for headers this response
     * already carries are left out; with {@code RUST}, they are set on the
     * response directly (replacing Spring's) and left out of the entity.
     * Uses only {@link HttpHeaders} methods present in Spring 6.2 and 7.
     *
     * <p>Runs on the ASYNC response executor: the servlet response is only
     * read and written while the async request is still open
     * ({@link #closeAsync()} not called yet), never after a timeout / error /
     * completion handed it back to the container (which may recycle it).
     */
    HttpHeaders dedupeCorsHeaders(HttpHeaders entityHeaders) {
        if (cors == null) {
            return entityHeaders;
        }
        synchronized (this) {
            if (rare().asyncClosed) {
                return entityHeaders;
            }
            boolean[] clash = {false};
            entityHeaders.forEach((name, values) -> clash[0] |= isCorsClash(name));
            if (!clash[0]) {
                return entityHeaders;
            }
            HttpHeaders kept = new HttpHeaders();
            entityHeaders.forEach((name, values) -> {
                if (!isCorsClash(name)) {
                    kept.addAll(name, values);
                } else if (cors == CorsHandling.RUST) {
                    boolean first = true;
                    for (String value : values) {
                        if (first) {
                            // Same bookkeeping as addHeader/setHeader: a proxy-error
                            // reset restores the filter-set value and drops Rust's.
                            rememberReplaced(name);
                            super.setHeader(name, value);
                            first = false;
                        } else {
                            super.addHeader(name, value);
                        }
                        remember(name, value);
                    }
                }
            });
            return kept;
        }
    }

    /**
     * The ASYNC request ended (timeout, error or completion): from now on the
     * executor-side {@link #dedupeCorsHeaders} leaves the servlet response
     * alone.  Waits for a de-duplication already in progress.
     */
    void closeAsync() {
        synchronized (this) {
            rare().asyncClosed = true;
        }
    }

    private boolean isCorsClash(String name) {
        return name.regionMatches(true, 0, CORS_PREFIX, 0, CORS_PREFIX.length())
                && super.containsHeader(name);
    }

    /**
     * Use {@code names} / {@code values} as the record of written headers,
     * when nothing is recorded yet. The caller then replays their entries
     * in order through {@link #addHeader}: each replayed entry is recorded at
     * an index no greater than its own, so it only ever overwrites entries the
     * caller already read. The arrays then belong to this response (returns
     * whether it took them) until {@link #returnWrittenStorage()}, which hands
     * them back to {@code pooled} (the pooled accumulator they came from, or
     * {@code null} when they are not pooled).
     */
    boolean adoptWrittenStorage(String[] names, String[] values,
            HeaderPolicy.ResponseHeaderAccumulator pooled) {
        if (writtenCount != 0 || names.length == 0) {
            return false;
        }
        writtenNames = names;
        writtenValues = values;
        lender = pooled;
        return true;
    }

    /**
     * The request ended on the thread that dispatched it: give adopted pooled
     * arrays back to their accumulator (cleared), so the next request does not
     * allocate them again. This response must not record headers afterwards.
     */
    void returnWrittenStorage() {
        HeaderPolicy.ResponseHeaderAccumulator pooled = lender;
        if (pooled == null) {
            return;
        }
        lender = null;
        String[] names = writtenNames;
        String[] values = writtenValues;
        int count = writtenCount;
        writtenNames = null;
        writtenValues = null;
        writtenCount = 0;
        if (names != null) {
            pooled.takeBack(names, values, count);
        }
    }

    private void remember(String name, String value) {
        if (name == null) {
            return;
        }
        if (writtenNames == null) {
            writtenNames = new String[8];
            writtenValues = new String[8];
        } else if (writtenCount == writtenNames.length) {
            writtenNames = java.util.Arrays.copyOf(writtenNames, writtenCount * 2);
            writtenValues = java.util.Arrays.copyOf(writtenValues, writtenCount * 2);
        }
        writtenNames[writtenCount] = name;
        writtenValues[writtenCount] = value;
        writtenCount++;
    }

    private boolean wrote(String name) {
        for (int i = 0; i < writtenCount; i++) {
            if (writtenNames[i].equalsIgnoreCase(name)) {
                return true;
            }
        }
        return false;
    }

    /** The first upstream write of the request-id header replaces the pre-set default. */
    private boolean claimsRequestId(String name) {
        if (requestIdHeader == null || upstreamRequestId || !requestIdHeader.equalsIgnoreCase(name)) {
            return false;
        }
        upstreamRequestId = true;
        return true;
    }

    /**
     * Discard what the proxy wrote, for a proxy-written error: the buffered
     * body always; the headers only when the proxy set any (via a full
     * {@code reset()} that restores every header it did not write).  The
     * request-id echo is re-applied.
     */
    void resetProxyOutput() {
        if (writtenCount == 0 && !upstreamRequestId) {
            resetBuffer();
            return;
        }
        Map<String, List<String>> foreign = new LinkedHashMap<>();
        for (String name : getHeaderNames()) {
            // getHeaders ignores case, so the first spelling answers for all of
            // them (Tomcat lists a filter's `Vary` and Rust's `vary` apart).
            if (name.equalsIgnoreCase("Content-Type")
                    || name.equalsIgnoreCase("Content-Length")
                    || (requestIdHeader != null && requestIdHeader.equalsIgnoreCase(name))
                    || containsName(foreign, name)) {
                continue;
            }
            Collection<String> current = getHeaders(name);
            List<String> values = current == null ? new ArrayList<>() : new ArrayList<>(current);
            if (writtenCount != 0) {
                // Drop one occurrence per value the proxy wrote under this name.
                for (int i = 0; i < writtenCount; i++) {
                    if (writtenNames[i].equalsIgnoreCase(name)) {
                        values.remove(writtenValues[i]);
                    }
                }
            }
            if (!values.isEmpty()) {
                foreign.put(name, values);
            }
        }
        if (rare != null && rare.replaced != null) {
            // A filter-set header a Rust value replaced: the Rust value was
            // dropped above, put the filter's back.
            rare.replaced.forEach((name, values) -> {
                if (!containsName(foreign, name)) {
                    foreign.put(name, values);
                }
            });
        }
        reset();
        foreign.forEach((name, values) -> values.forEach(value -> super.addHeader(name, value)));
    }

    private static boolean containsName(Map<String, List<String>> headers, String name) {
        for (String key : headers.keySet()) {
            if (key.equalsIgnoreCase(name)) {
                return true;
            }
        }
        return false;
    }

    /** A reset (proxy-written error) drops every header; keep echoing the request id. */
    @Override
    public void reset() {
        super.reset();
        // Borrowed pooled arrays go back now; the record restarts empty.
        returnWrittenStorage();
        writtenNames = null;
        writtenValues = null;
        writtenCount = 0;
        if (rare != null) {
            rare.replaced = null;
        }
        upstreamRequestId = false;
        if (defaultApplied) {
            applyDefaultRequestId();
        }
    }

    void markPanicked() {
        panicked = true;
    }

    boolean panicked() {
        return panicked;
    }

    /** The wire flagged {@code handler_ran}: tell the attached exchange (its WARN wording). */
    void markHandlerRan() {
        if (exchange != null) {
            exchange.handlerRan = true;
        }
    }

    /** {@link #markHandlerRan()} when {@code response} is a proxy wrapper. */
    static void markHandlerRan(HttpServletResponse response) {
        if (response instanceof ProxyServletResponse proxied) {
            proxied.markHandlerRan();
        }
    }

    /** Flag {@code response} as panicked when it is a proxy wrapper. */
    static void markPanicked(HttpServletResponse response) {
        if (response instanceof ProxyServletResponse proxied) {
            proxied.markPanicked();
        }
    }

    /** Whether {@code response} is a proxy wrapper flagged as panicked. */
    static boolean panicked(HttpServletResponse response) {
        return response instanceof ProxyServletResponse proxied && proxied.panicked();
    }
}
