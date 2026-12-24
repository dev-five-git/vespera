package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletResponse;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.Objects;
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
 * <p>Every method reaches {@link #dispatch}: the built-in
 * {@link SmartDispatchModeResolver} sends small safe <em>and</em> (since
 * 0.10.0) small unsafe requests here on a platform thread. The handler runs
 * once; an unsafe request whose response could not be delivered (no stash
 * handle, or an expired entry) is answered {@code 500} and flagged
 * {@code handler_ran} instead of being re-run.  A request served through another path is
 * recorded on the {@link ProxyExchange} ({@link DispatchEvent#mode()}).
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
    /**
     * The proxy's {@code max-buffered-response-bytes} ({@code 0} = none), set by
     * the controller: the fallback cap for a response that came back through
     * the heap fallback (see {@link #dispatch}).
     */
    long maxBufferedResponseBytes;
    /** The controller's native calls, for a request this class streams instead. */
    ProxyNatives natives = ProxyNatives.JNI;

    /** The pooled native dispatch, a seam so tests can stand in for the native call. */
    @FunctionalInterface
    interface PooledDispatch {
        ByteBuffer dispatch(
                String appName, String method, String path, String query,
                VesperaBridge.HeaderSource headers, byte[] body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual);

        /**
         * {@link #dispatch(String, String, String, String, VesperaBridge.HeaderSource, byte[], boolean, boolean)}
         * for a caller holding this thread's {@link BridgeThreadState} ({@code null}
         * on a virtual thread); the production dispatch encodes into it
         * instead of looking it up again.
         */
        default ByteBuffer dispatch(BridgeThreadState state,
                String appName, String method, String path, String query,
                VesperaBridge.HeaderSource headers, byte[] body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual) {
            return dispatch(appName, method, path, query, headers, body, retryOnOverflow, currentThreadIsVirtual);
        }

        /**
         * {@link #dispatch(BridgeThreadState, String, String, String, String, VesperaBridge.HeaderSource, byte[], boolean, boolean)}
         * for a body the production dispatch copies straight into the pooled
         * request buffer; a seam without pooled buffers gets it as an array.
         */
        default ByteBuffer dispatch(BridgeThreadState state,
                String appName, String method, String path, String query,
                VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual) {
            return dispatch(state, appName, method, path, query, headers, body.toBytes(),
                    retryOnOverflow, currentThreadIsVirtual);
        }
    }

    /** The production {@link PooledDispatch}: the native pooled dispatch. */
    private static final PooledDispatch NATIVE_POOLED = new PooledDispatch() {
        @Override
        public ByteBuffer dispatch(String appName, String method, String path, String query,
                VesperaBridge.HeaderSource headers, byte[] body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual) {
            return dispatchPooled(appName, method, path, query, headers, body,
                    retryOnOverflow, currentThreadIsVirtual);
        }

        @Override
        public ByteBuffer dispatch(BridgeThreadState state, String appName, String method, String path,
                String query, VesperaBridge.HeaderSource headers, byte[] body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual) {
            BridgeInputChecks.requireRequest(method, path);
            return VesperaDirectBufferPool.dispatchProxyPooled(
                    state, appName, method, path, query, headers, body, retryOnOverflow,
                    currentThreadIsVirtual,
                    currentThreadIsVirtual ? ParkingDispatch::park : VesperaBridge::dispatchBytes,
                    DirectStash.RESUMABLE, DirectStash.NATIVE, true);
        }

        @Override
        public ByteBuffer dispatch(BridgeThreadState state, String appName, String method, String path,
                String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                boolean retryOnOverflow, boolean currentThreadIsVirtual) {
            BridgeInputChecks.requireRequest(method, path);
            return VesperaDirectBufferPool.dispatchProxyPooled(
                    state, appName, method, path, query, headers, null, body, retryOnOverflow,
                    currentThreadIsVirtual,
                    currentThreadIsVirtual ? ParkingDispatch::park : VesperaBridge::dispatchBytes,
                    DirectStash.RESUMABLE, DirectStash.NATIVE, true);
        }
    };

    DirectModeDispatcher(boolean retryOnOverflow) {
        this(retryOnOverflow, NATIVE_POOLED);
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
        dispatch(response, appName, method, path, query, headers, body, null, currentThreadIsVirtual, exchange);
    }

    /**
     * {@link #dispatch(HttpServletResponse, String, String, String, String, VesperaBridge.HeaderSource, byte[], Boolean, ProxyExchange)}
     * for a request body that is either the array {@code body} or, when
     * {@code source} is not {@code null}, read by it straight into the pooled
     * request buffer ({@link DirectRequestBody}: no body-sized array). A
     * fallback that has to send the request again asks {@code source} for the
     * array then.
     */
    void dispatch(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body, VesperaDirectBufferPool.PooledBody source,
            Boolean currentThreadIsVirtual, ProxyExchange exchange) throws IOException {
        boolean retry = shouldRetry(retryOnOverflow, method);
        boolean virtual = currentThreadIsVirtual == null
                ? VesperaDirectBufferPool.currentThreadIsVirtual()
                : currentThreadIsVirtual.booleanValue();
        // The one ThreadLocal lookup of this request: encode buffer, pooled
        // buffers, header scratch and body scratch all come from it.
        BridgeThreadState state = virtual ? null : BridgeThreadState.current().forNewDispatch();
        ByteBuffer wireResp;
        try {
            // Encodes straight into the pooled direct buffer — no
            // intermediate wire-sized byte[].
            wireResp = source != null
                    ? pooled.dispatch(state, appName, method, path, query, headers, source, retry, virtual)
                    : pooled.dispatch(state, appName, method, path, query, headers, body, retry, virtual);
        } catch (DirectRequestBody.ReadFailure unread) {
            // The request body could not be read: nothing was dispatched.
            throw unread.getCause();
        } catch (StashedOverflowException stashed) {
            // The finished response (an event stream, or larger than the
            // pooled buffer cap) is still held on the Rust side: stream it
            // instead of re-running the handler, and stream this route up
            // front next time.
            overflowMemory.recordOverflow(appName, method, path, query);
            ProxyExchange.servedAs(exchange, DispatchMode.STREAMING);
            StreamSink sink;
            try {
                sink = new StreamSink(natives, response, method, null, null, stashed);
            } catch (IOException | RuntimeException | Error noStream) {
                // The response stream cannot be had (a filter already took
                // the writer, the client is gone): nobody will stream this
                // entry, so free the finished response natively now instead
                // of holding it, counted against the stash ceilings, until
                // its TTL. The handler ran and its response is lost.
                try {
                    stashed.discard();
                } catch (Throwable discardFailure) {
                    noStream.addSuppressed(discardFailure);
                }
                markHandlerRan(exchange, response);
                throw noStream;
            }
            streamHeaderFirst(response, exchange, sink, sink);
            return;
        } catch (VesperaDirectBufferPool.PooledFallbackRejectedException rejected) {
            // oversize-policy=throw refused the heap fallback before anything
            // was dispatched (virtual thread / request beyond the pool cap):
            // no handler ran and no response overflowed, so stream this one
            // request (any method — it runs once) without remembering the
            // route as an overflowing one.
            ProxyExchange.servedAs(exchange, DispatchMode.STREAMING);
            streamResponse(response, appName, method, path, query, headers, bytes(body, source), exchange);
            return;
        } catch (VesperaDirectBufferPool.ResponseLostException lost) {
            markHandlerRan(exchange, response);
            throw lost;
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
                streamResponse(response, appName, method, path, query, headers, bytes(body, source), exchange);
                return;
            }
            // Retry disabled: re-running could return a different response,
            // so fail instead of double-executing. The throw reaches the
            // controller's failure path: the client gets the generic 500 body,
            // and the size and mode hint ride along as the cause of the WARN.
            // The handler ran and its response is gone: the WARN says so for
            // an unsafe method (no blind retry).
            markHandlerRan(exchange, response);
            throw new VesperaBridge.BufferTooSmallException(overflow.requiredSize(),
                    "vespera DIRECT overflow: response needs " + overflow.requiredSize()
                    + " bytes; route this request via BIDIRECTIONAL_STREAMING");
        }

        if (maxBufferedResponseBytes > 0 && wireResp.hasArray()) {
            // The heap fallback (a virtual thread, or a request beyond the pool
            // cap): a whole buffered response in a byte[], like SYNC, so it
            // gets SYNC's fallback cap when the native one is not known to be
            // at least as strict. The pooled path needs none: it is bounded by
            // the pool cap, and what exceeds that is streamed from the stash.
            VesperaProxyController.rejectOversizedBufferedResponse(wireResp.array(),
                    VesperaProxyController.javaResponseCap(maxBufferedResponseBytes), response);
        }

        if (state != null) {
            state.delivering = true;
        }
        try {
            // Commit status + headers parsed straight from the direct buffer —
            // no byte[] copy, no DecodedResponse object graph. addHeader on the
            // still-uncommitted response is equivalent to setHeader for a
            // header's first value and appends for multi-valued headers
            // (e.g. set-cookie).
            int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wireResp, response, method, state);

            // Stream the body region of the direct buffer: straight to the
            // container through Servlet 6.1's write(ByteBuffer) when the stream
            // overrides it (ServletByteBufferWrite), else through an explicit
            // per-thread heap scratch (Channels.newChannel(OutputStream) would
            // allocate its own temporary heap buffer per write).
            if (bodyLen > 0) {
                // state is null on a virtual thread, which never gets one: a heap
                // response is written from its array, anything else through a
                // scratch of its own.
                if (response instanceof ProxyServletResponse proxied) {
                    proxied.writeDirectBody(wireResp, state);
                } else {
                    DirectBodyCopy.writeDirectBody(wireResp, response.getOutputStream(), state);
                }
            }
        } finally {
            // Written or given up: the buffers are free for this thread's next dispatch.
            if (state != null) {
                state.delivering = false;
            }
        }
    }

    /** The request body as an array: {@code body}, or what {@code source} (nullable) holds or reads now. */
    private static byte[] bytes(byte[] body, VesperaDirectBufferPool.PooledBody source) throws IOException {
        if (source == null) {
            return body;
        }
        try {
            return source.toBytes();
        } catch (DirectRequestBody.ReadFailure unread) {
            throw unread.getCause();
        }
    }

    /** Flag the request as {@code handler_ran} on whichever of the two is at hand. */
    private static void markHandlerRan(ProxyExchange exchange, HttpServletResponse response) {
        if (exchange != null) {
            exchange.handlerRan = true;
        } else {
            ProxyServletResponse.markHandlerRan(response);
        }
    }

    /**
     * Response-only streaming — request body materialised, response
     * streams chunk-by-chunk to the servlet output stream.  Status
     * and headers commit through the JNI header callback BEFORE the
     * first body byte hits the wire.  The {@code STREAMING} mode and the
     * DIRECT overflow fallback.  {@code exchange} (nullable) is completed
     * with the stream's failure when the proxy answers it (see
     * {@link #streamHeaderFirst(HttpServletResponse, ProxyExchange, HeaderFailures, HeaderFirstStream)}).
     */
    private void streamResponse(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body, ProxyExchange exchange) throws IOException {
        StreamSink sink = new StreamSink(natives, response, method,
                VesperaBridge.encodeRequest(appName, method, path, query, headers, body), null, null);
        streamHeaderFirst(response, exchange, sink, sink);
    }

    /**
     * A header-first failure source: {@link #suppressInto} attaches the
     * failure its header callback threw (if any) to the native abort.
     */
    interface HeaderFailures {
        void suppressInto(Throwable aborted);
    }

    /**
     * Everything one header-first response stream needs, in one object: the
     * header callback (applies the wire header, remembers the
     * {@link RuntimeException} it threw), the body sink (drops writes once the
     * committed status / method forbids a body) and the native call itself.
     *
     * <p>The native side clears a Java exception thrown by the callback and
     * aborts with a cause-less {@link VesperaStreamAbortedException};
     * {@link #suppressInto} attaches the callback's own failure to that abort so
     * the WARN line shows it.
     */
    static final class StreamSink extends OutputStream
            implements Consumer<byte[]>, HeaderFirstStream, HeaderFailures {
        private final ProxyNatives natives;
        private final HttpServletResponse response;
        private final String method;
        private final OutputStream out;
        /** The wire request, or only its header with {@link #requestBody} ({@code null} when streaming {@link #stashed}). */
        private final byte[] wireReq;
        /** The body Rust pulls while it answers (bidirectional streaming), else {@code null}. */
        private final InputStream requestBody;
        private final StashedOverflowException stashed;
        private boolean permitsBody = true;
        /** Written by the callback thread, read once the native call returned. */
        private volatile RuntimeException thrown;

        StreamSink(ProxyNatives natives, HttpServletResponse response, String method, byte[] wireReq,
                InputStream requestBody, StashedOverflowException stashed) throws IOException {
            this.natives = natives;
            this.response = response;
            this.method = method;
            this.out = Objects.requireNonNull(response.getOutputStream(), "delegate");
            this.wireReq = wireReq;
            this.requestBody = requestBody;
            this.stashed = stashed;
        }

        @Override
        public void run() throws IOException {
            if (stashed != null) {
                stashed.streamTo(this, this);
            } else if (requestBody != null) {
                natives.streamBoth(wireReq, this, requestBody, this);
            } else {
                natives.stream(wireReq, this, this);
            }
        }

        @Override
        public void accept(byte[] header) {
            try {
                permitsBody = WireResponseWriter.applyDecodedHeader(header, response, method)
                        && WireResponseWriter.requestMethodPermitsBody(method);
            } catch (RuntimeException failure) {
                thrown = failure;
                throw failure;
            }
        }

        @Override
        public void write(int b) throws IOException {
            if (permitsBody) {
                out.write(b);
            }
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (permitsBody) {
                out.write(b, off, len);
            }
        }

        @Override
        public void flush() throws IOException {
            out.flush();
        }

        @Override
        public void suppressInto(Throwable aborted) {
            suppress(thrown, aborted);
        }
    }

    /** Attach {@code failure} (nullable) to {@code aborted} as a suppressed exception, once. */
    static void suppress(RuntimeException failure, Throwable aborted) {
        if (failure != null && failure != aborted && aborted.getCause() != failure) {
            aborted.addSuppressed(failure);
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
            HeaderFailures header, HeaderFirstStream stream) throws IOException {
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
