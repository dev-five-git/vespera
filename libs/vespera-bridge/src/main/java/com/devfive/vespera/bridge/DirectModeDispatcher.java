package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletResponse;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.function.Consumer;

/**
 * The proxy's {@link DispatchMode#DIRECT} path: a pooled direct-buffer
 * dispatch plus its overflow handling, and the adaptive
 * {@link DirectOverflowMemory} that streams known-large routes up front.
 *
 * <p>An overflow normally runs the handler <em>once</em>: the finished
 * response is kept on the Rust side (the overflow stash) and either fetched
 * into a grown pooled buffer or, beyond the pool cap / for an event stream,
 * streamed from the stash.  Only when the native side hands back no stash
 * entry does the legacy fallback apply: a safe-method re-run through
 * response streaming ({@code direct-retry-on-overflow}), which runs the
 * handler a second time.
 *
 * <p>Only <em>safe</em> methods reach {@link #dispatch}: the controller
 * downgrades every other method to {@code SYNC} first, because of that
 * legacy re-run.  A request served through another path is recorded on the
 * {@link ProxyExchange} ({@link DispatchEvent#mode()}).
 */
final class DirectModeDispatcher {

    // Adaptive DIRECT-overflow avoidance: routes that overflowed the pooled
    // direct buffer once are streamed up front thereafter, removing the
    // repeated overflow (whole response stashed, then streamed) a known-large
    // (download) route would otherwise pay on every request. Internal state,
    // so it is created directly rather than injected.
    private final DirectOverflowMemory overflowMemory = new DirectOverflowMemory();
    private final boolean retryOnOverflow;
    private final PooledDispatch pooled;

    /** The pooled native dispatch, a seam so tests can stand in for the native call. */
    @FunctionalInterface
    interface PooledDispatch {
        ByteBuffer dispatch(
                String appName, String method, String path, String query,
                VesperaBridge.HeaderSource headers, byte[] body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual);
    }

    DirectModeDispatcher(boolean retryOnOverflow) {
        this(retryOnOverflow, DirectModeDispatcher::dispatchPooled);
    }

    DirectModeDispatcher(boolean retryOnOverflow, PooledDispatch pooled) {
        this.retryOnOverflow = retryOnOverflow;
        this.pooled = pooled;
    }

    /**
     * Whether a route that would take DIRECT overflowed before and should be
     * streamed up front instead.  A single volatile read until the first
     * overflow is recorded, so non-overflowing apps pay nothing.
     */
    boolean shouldAvoidDirect(String appName, String method, String path, String query) {
        return overflowMemory.shouldAvoidDirect(appName, method, path, query);
    }

    /**
     * Whether a stash-less response overflow may re-run the handler: "safe"
     * per RFC 9110 (GET/HEAD/OPTIONS) and retry enabled. The replayed response
     * may differ (timestamps, random IDs). Idempotent-but-unsafe methods
     * (PUT/DELETE) are excluded: their second run can return a different
     * response (e.g. DELETE → 204 then 404). This gates only that legacy
     * re-run. The proxy's pooled dispatch keeps the native overflow stash, so
     * an overflow is fetched into a grown buffer for every method without
     * re-running the handler; only an overflow with no stash handle falls
     * back to this policy, where a re-run that is not allowed (a non-safe
     * method, or retry disabled) makes the proxy answer {@code 500} (the
     * dispatch layer throws {@link VesperaBridge.BufferTooSmallException}).
     */
    static boolean shouldRetry(boolean retryOnOverflow, String method) {
        return retryOnOverflow && HttpMethods.isSafe(method);
    }

    /**
     * Direct-buffer dispatch — the request body is materialised (DIRECT is
     * gated to small bounded payloads by the resolver) and the response is
     * served from the pooled direct buffer without a {@code byte[]}: the
     * header slice is decoded to commit status/headers, then the body region
     * is channelled straight into the servlet output stream.
     */
    void dispatch(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body,
            Boolean currentThreadIsVirtual, ProxyExchange exchange) throws IOException {
        boolean retry = shouldRetry(retryOnOverflow, method);
        ByteBuffer wireResp;
        try {
            // Encodes straight into the pooled direct buffer — no
            // intermediate wire-sized byte[].
            wireResp = pooled.dispatch(
                    appName, method, path, query, headers, body, retry,
                    currentThreadIsVirtual == null
                            ? VesperaDirectBufferPool.currentThreadIsVirtual()
                            : currentThreadIsVirtual.booleanValue());
        } catch (StashedOverflowException stashed) {
            // The finished response (an event stream, or larger than the
            // pooled buffer cap) is still held on the Rust side: stream it
            // instead of re-running the handler, and stream this route up
            // front next time.
            overflowMemory.recordOverflow(appName, method, path, query);
            ProxyExchange.servedAs(exchange, DispatchMode.STREAMING);
            WireResponseWriter.BodyPermittingOutputStream bodyOut =
                    new WireResponseWriter.BodyPermittingOutputStream(response.getOutputStream(), method);
            HeaderConsumer header = new HeaderConsumer(headerBytes -> bodyOut.applyPermitsBody(
                    WireResponseWriter.applyDecodedHeader(headerBytes, response, method)));
            streamHeaderFirst(response, exchange, header, () -> stashed.streamTo(header, bodyOut));
            return;
        } catch (VesperaDirectBufferPool.PooledFallbackRejectedException rejected) {
            // oversize-policy=throw refused the heap fallback before anything
            // was dispatched (virtual thread / request beyond the pool cap):
            // no handler ran and no response overflowed, so stream this one
            // request (any method — it runs once) without remembering the
            // route as an overflowing one.
            ProxyExchange.servedAs(exchange, DispatchMode.STREAMING);
            streamResponse(response, appName, method, path, query, headers, body, exchange);
            return;
        } catch (VesperaBridge.BufferTooSmallException overflow) {
            // The first dispatch already ran; its oversized result was discarded.
            if (retry) {
                // Safe method + retry enabled: the response is larger than the
                // pooled direct buffer's hard cap. Re-route through response
                // streaming so a large download streams chunk-by-chunk instead
                // of being heap-buffered (a dispatchBytes fallback could spike
                // the JVM heap on multi-GiB responses). A safe re-run is not
                // intended to mutate state, but its response may differ
                // (timestamps, random IDs). The DIRECT path has not committed
                // yet, so streaming takes over cleanly.
                //
                // Remember this route so the NEXT request to it streams up
                // front — recorded only here, where we actually fall back.
                overflowMemory.recordOverflow(appName, method, path, query);
                ProxyExchange.servedAs(exchange, DispatchMode.STREAMING);
                streamResponse(response, appName, method, path, query, headers, body, exchange);
                return;
            }
            // Retry disabled: re-running could return a different response,
            // so fail instead of double-executing. The throw reaches the
            // controller's failure path: the client gets the generic 500 body,
            // and the size and mode hint ride along as the cause of the WARN.
            throw new VesperaBridge.BufferTooSmallException(overflow.requiredSize(),
                    "vespera DIRECT overflow: response needs " + overflow.requiredSize()
                    + " bytes; route this request via BIDIRECTIONAL_STREAMING");
        }

        // Commit status + headers parsed straight from the direct buffer —
        // no byte[] copy, no DecodedResponse object graph. addHeader on the
        // still-uncommitted response is equivalent to setHeader for a
        // header's first value and appends for multi-valued headers
        // (e.g. set-cookie).
        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wireResp, response, method);

        // Stream the body region of the direct buffer with an explicit
        // per-thread heap scratch (Channels.newChannel(OutputStream) would
        // allocate its own temporary heap buffer per write).
        if (bodyLen > 0) {
            VesperaDirectBufferPool.writeDirectBody(wireResp, response.getOutputStream());
        }
    }

    /**
     * Response-only streaming — request body materialised, response
     * streams chunk-by-chunk to the servlet output stream.  Status
     * and headers commit through the JNI header callback BEFORE the
     * first body byte hits the wire.  The {@code STREAMING} mode and the
     * DIRECT overflow fallback.  {@code exchange} (nullable) is completed
     * with the stream's failure when the proxy answers it (see
     * {@link #streamHeaderFirst(HttpServletResponse, ProxyExchange, HeaderConsumer, HeaderFirstStream)}).
     */
    static void streamResponse(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body, ProxyExchange exchange) throws IOException {
        byte[] wireReq = VesperaBridge.encodeRequest(
                appName, method, path, query, headers, body);
        WireResponseWriter.BodyPermittingOutputStream bodyOut =
                new WireResponseWriter.BodyPermittingOutputStream(response.getOutputStream(), method);
        HeaderConsumer header = new HeaderConsumer(headerBytes -> bodyOut.applyPermitsBody(
                WireResponseWriter.applyDecodedHeader(headerBytes, response, method)));
        streamHeaderFirst(response, exchange, header,
                () -> VesperaBridge.dispatchStreamingWithHeader(wireReq, header, bodyOut));
    }

    /**
     * The header callback of a header-first native call, remembering the
     * {@link RuntimeException} it threw.  The native side clears a Java
     * exception thrown by the callback and aborts with a cause-less
     * {@link VesperaStreamAbortedException}; {@link #suppressInto} attaches the
     * callback's own failure to that abort so the WARN line shows it.
     */
    static final class HeaderConsumer implements Consumer<byte[]> {
        private final Consumer<byte[]> delegate;
        /** Written by the callback thread, read once the native call returned. */
        private volatile RuntimeException thrown;

        HeaderConsumer(Consumer<byte[]> delegate) {
            this.delegate = delegate;
        }

        @Override
        public void accept(byte[] header) {
            try {
                delegate.accept(header);
            } catch (RuntimeException failure) {
                thrown = failure;
                throw failure;
            }
        }

        /** Attach the callback's failure, if any, to {@code aborted} as a suppressed exception. */
        void suppressInto(Throwable aborted) {
            RuntimeException failure = thrown;
            if (failure != null && failure != aborted && aborted.getCause() != failure) {
                aborted.addSuppressed(failure);
            }
        }
    }

    /**
     * A header-first streaming native call.  The natives throw
     * {@link VesperaStreamAbortedException} without declaring it (their
     * public signatures predate it); this seam makes the checked exception
     * catchable.
     */
    @FunctionalInterface
    interface HeaderFirstStream {
        void run() throws IOException;
    }

    /**
     * Run {@code stream}, then flush.  A failure after the Rust header was
     * applied (a panic, a body error) answers a proxy {@code 500} while the
     * response is still uncommitted, and is rethrown once it is committed so
     * the container aborts the connection (see
     * {@link ProxyErrors#writeStreamAbort}).
     */
    static void streamHeaderFirst(HttpServletResponse response, HeaderFirstStream stream)
            throws IOException {
        streamHeaderFirst(response, null, null, stream);
    }

    /**
     * {@link #streamHeaderFirst(HttpServletResponse, HeaderFirstStream)}, plus:
     * a failure of {@code header} (nullable) is attached to the abort, and when
     * the proxy answers the abort itself, {@code exchange} (nullable) is
     * completed with it as the cause (first-wins, as the bidirectional path
     * does), so the WARN line and the observers see why.  A committed failure is
     * rethrown and the caller's catch completes the exchange with it.
     */
    static void streamHeaderFirst(HttpServletResponse response, ProxyExchange exchange,
            HeaderConsumer header, HeaderFirstStream stream) throws IOException {
        try {
            stream.run();
        } catch (IOException aborted) {
            if (header != null) {
                header.suppressInto(aborted);
            }
            if (!ProxyErrors.writeStreamAbort(response, aborted, false)) {
                throw aborted;
            }
            if (exchange != null) {
                exchange.complete(response.getStatus(), ProxyServletResponse.panicked(response), aborted);
            }
            return;
        }
        response.getOutputStream().flush();
    }

    /**
     * Pooled direct dispatch whose heap fallback parks instead of pinning on
     * a virtual thread ({@link ParkingDispatch#park}).
     */
    static ByteBuffer dispatchPooled(
            String appName,
            String method,
            String path,
            String query,
            VesperaBridge.HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual) {
        BridgeInputChecks.requireRequest(method, path);
        return VesperaDirectBufferPool.dispatchDirectPooled(
                appName, method, path, query, headers, body, retryOnOverflow, currentThreadIsVirtual,
                currentThreadIsVirtual ? ParkingDispatch::park : VesperaBridge::dispatchBytes, true);
    }
}
