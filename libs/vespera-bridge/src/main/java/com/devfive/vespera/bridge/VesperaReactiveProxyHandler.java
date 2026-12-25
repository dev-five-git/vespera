package com.devfive.vespera.bridge;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebHandler;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Scheduler;
import reactor.core.scheduler.Schedulers;

import java.io.IOException;
import java.io.OutputStream;
import java.util.List;
import java.util.Locale;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.RejectedExecutionException;
import java.util.function.Consumer;

/**
 * Catch-all Spring WebFlux proxy — the reactive counterpart of
 * {@link VesperaProxyController}, autoconfigured by
 * {@link VesperaBridgeReactiveAutoConfiguration} in a
 * {@code REACTIVE} web application (gated by
 * {@code vespera.bridge.controller-enabled}, default {@code true}) and mapped
 * by {@link VesperaReactiveHandlerMapping} to
 * {@code vespera.bridge.include-patterns} minus {@code exclude-patterns}.
 *
 * <p>Every URL published in vespera's generated {@code openapi.json} is
 * reachable at the same URL (relative to {@code spring.webflux.base-path}).
 * Per request the handler
 *
 * <ol>
 *   <li>resolves the target app ({@link ReactiveAppNameResolver}; an
 *       {@link UnknownAppException} answers {@code 404}) and the trusted
 *       principal ({@link ReactivePrincipalResolver});</li>
 *   <li>aggregates the request body without blocking, capped by
 *       {@code vespera.bridge.max-buffered-request-bytes} ({@code 413} when
 *       exceeded);</li>
 *   <li>dispatches with {@link VesperaBridge#dispatch(byte[])} — the
 *       non-blocking {@code dispatchAsync} path; nothing ever blocks a Netty
 *       event loop. When the client disconnects, the Reactor subscription is
 *       cancelled and the dispatch future with it, which aborts the Rust
 *       handler ({@code cancel-on-disconnect}) and frees its
 *       {@code vespera.async.maxInFlight} slot. With
 *       {@code vespera.bridge.reactive-poll-first} the event loop runs the
 *       handler itself up to its first wait, and only one that waits goes to a
 *       Tokio worker;</li>
 *   <li>writes the buffered response (zero-copy view of the wire body),
 *       capped by {@code vespera.bridge.max-buffered-response-bytes}.</li>
 * </ol>
 *
 * <p><strong>Streaming responses:</strong> a non-{@code HEAD} request whose
 * {@code Accept} names a streaming media type ({@code text/event-stream},
 * {@code application/x-ndjson}, {@code application/stream+json}) is served
 * by the native response-streaming symbol
 * ({@link VesperaBridge#dispatchStreamingWithHeader}) on a dedicated, bounded
 * {@link VesperaStreamingExecutor} (never Reactor's shared
 * {@code boundedElastic}), bridged with backpressure: each stream occupies one
 * streaming thread while it runs, and a client disconnect stops the Rust
 * stream at its next write or pause. When every streaming thread is busy and the
 * streaming queue is full ({@code vespera.bridge.reactive-streaming.*}), the
 * request is answered {@code 503} before anything is committed.
 *
 * <p>A bodyless {@code GET} whose {@code Accept} could still match a stream
 * (none, {@code *}{@code /*}, {@code text/*}, {@code application/*}) takes the
 * same header-first path, since an event stream it did not ask for would
 * never complete on the buffered path. Its body is held in Java until it is
 * complete (written with its {@code Content-Length}, like a buffered
 * response) or turns out to be a stream: an event / NDJSON
 * {@code Content-Type}, a Rust body that has to wait for its next frame, or
 * more than {@code min(max-buffered-response-bytes, }{@value #IMPLICIT_BUFFER_BYTES}{@code )}
 * bytes ({@value #IMPLICIT_BUFFER_BYTES} when the cap is unlimited). When the streaming
 * executor is saturated such a request falls back to the buffered path
 * instead of {@code 503}. Like every streamed response (and the servlet
 * proxy's SYNC / DIRECT modes) it is not cancelled while the Rust handler is
 * still working on the header; a disconnect stops it at its next write or pause. A
 * concrete non-streaming {@code Accept} ({@code application/json}) keeps the
 * cancellable buffered path.
 *
 * <p>Proxy-side errors use the same plain-text shape as the servlet proxy
 * ({@link ProxyErrors}); request ids, {@link DispatchObserver}s (Micrometer)
 * and {@link CorsHandling} behave as in {@link VesperaProxyController}. A
 * request cancelled by the client is reported to observers with status
 * {@value #CLIENT_CLOSED_REQUEST}.
 */
public class VesperaReactiveProxyHandler implements WebHandler {

    private static final Logger log = LoggerFactory.getLogger(VesperaReactiveProxyHandler.class);

    /** Status reported to observers for a request the client cancelled (nginx convention). */
    public static final int CLIENT_CLOSED_REQUEST = 499;

    /** Size of the body chunks a streamed response is split into. */
    static final int STREAM_CHUNK_BYTES = 64 * 1024;

    /** Body bytes an implicitly streamed GET holds back for a {@code Content-Length} before streaming. */
    static final int IMPLICIT_BUFFER_BYTES = 1024 * 1024;

    /** Native seam: the real {@link VesperaBridge} natives, or a test fake. */
    interface Transport {
        boolean isInitialized();

        /** Non-blocking dispatch; the future always completes with a wire response. */
        CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest);

        /**
         * {@link #dispatchAsync} by an event loop that polls the handler once itself: the future is already
         * complete when that was enough. Only called with {@link #pollFirst}.
         */
        default CompletableFuture<byte[]> dispatchOnEventLoop(byte[] wireRequest) {
            return dispatchAsync(wireRequest);
        }

        /** Blocking response-streaming dispatch with a header-first callback. */
        void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body)
                throws IOException;
    }

    static final Transport NATIVE = new Transport() {
        @Override
        public boolean isInitialized() {
            return VesperaBridge.isInitialized();
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            try {
                // The same native dispatch as VesperaBridge.dispatch, with a future that
                // calls its one listener itself (no whenComplete stage).
                return AsyncDispatch.dispatchListening(wireRequest);
            } catch (UnsatisfiedLinkError unlinked) {
                throw notInitialized(unlinked);
            }
        }

        @Override
        public CompletableFuture<byte[]> dispatchOnEventLoop(byte[] wireRequest) {
            try {
                return AsyncDispatch.dispatchOnEventLoop(wireRequest);
            } catch (UnsatisfiedLinkError unlinked) {
                throw notInitialized(unlinked);
            }
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body) {
            try {
                VesperaBridge.dispatchStreamingWithHeader(wireRequest, headerConsumer, body);
            } catch (UnsatisfiedLinkError unlinked) {
                throw notInitialized(unlinked);
            }
        }
    };

    private final ReactiveAppNameResolver appResolver;
    /** {@code null} when no principal is forwarded ({@link ReactivePrincipalResolver#none()}). */
    private final ReactivePrincipalResolver principalResolver;
    final long maxBufferedRequestBytes;
    final long maxBufferedResponseBytes;
    /** Request-id header as configured, or {@code null} when disabled. */
    private final String requestIdHeader;
    /** {@link #requestIdHeader} lower-cased, as forwarded to Rust. */
    private final String requestIdHeaderLower;
    private final List<DispatchObserver> observers;
    private final CorsHandling cors;
    private final String appSelectionHeader;
    private final AppTags appTags;
    final Transport transport;
    /**
     * Where a buffered response is written once the native future completed (off the Tokio worker) when
     * the server shows no event loop for it ({@link ReactorNettyRequest#eventLoop}).
     */
    final Scheduler completionScheduler;
    /** Where the blocking native streaming dispatch runs. */
    private final VesperaStreamingExecutor streamingExecutor;
    /** Whether the event loop polls the handler of a buffered request first ({@link ReactiveProxyCall#buffered}). */
    final boolean pollFirst;
    /** The autoconfiguration sets its own before the first request; {@code null}: no WebSockets. */
    ReactiveWebSockets webSockets = new ReactiveWebSockets(List.of());

    /** Handler with the defaults: no principal, 64 MiB buffered caps, no request ids. */
    public VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver) {
        this(appResolver, null, VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES, null, List.of(), null);
    }

    /**
     * Constructor with a default {@link VesperaStreamingExecutor}
     * ({@link VesperaStreamingExecutor#defaultMaxThreads()} threads,
     * {@value VesperaStreamingExecutor#DEFAULT_MAX_QUEUED} queued) owned by
     * this handler; its idle threads time out on their own.
     *
     * @see #VesperaReactiveProxyHandler(ReactiveAppNameResolver, ReactivePrincipalResolver, long,
     *      long, String, List, CorsHandling, VesperaStreamingExecutor)
     */
    public VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver,
                                       ReactivePrincipalResolver principalResolver,
                                       long maxBufferedRequestBytes,
                                       long maxBufferedResponseBytes,
                                       String requestIdHeader,
                                       List<DispatchObserver> observers,
                                       CorsHandling cors) {
        this(appResolver, principalResolver, maxBufferedRequestBytes, maxBufferedResponseBytes,
                requestIdHeader, observers, cors,
                new VesperaStreamingExecutor(0, VesperaStreamingExecutor.DEFAULT_MAX_QUEUED));
    }

    /**
     * {@link #VesperaReactiveProxyHandler(ReactiveAppNameResolver, ReactivePrincipalResolver, long, long,
     * String, List, CorsHandling, VesperaStreamingExecutor, boolean) The full constructor} without
     * {@code pollFirst}.
     */
    public VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver,
                                       ReactivePrincipalResolver principalResolver,
                                       long maxBufferedRequestBytes,
                                       long maxBufferedResponseBytes,
                                       String requestIdHeader,
                                       List<DispatchObserver> observers,
                                       CorsHandling cors,
                                       VesperaStreamingExecutor streamingExecutor) {
        this(appResolver, principalResolver, maxBufferedRequestBytes, maxBufferedResponseBytes,
                requestIdHeader, observers, cors, streamingExecutor, false);
    }

    /**
     * Full constructor (used by the autoconfiguration).
     *
     * @param principalResolver       trusted principal forwarded to Rust, or {@code null} for none
     * @param maxBufferedRequestBytes request body cap ({@code 413}); {@code <= 0} = only the
     *                                single-array bound (64 MiB for an unknown length)
     * @param maxBufferedResponseBytes response body cap ({@code 500}); {@code <= 0} = none
     * @param requestIdHeader         request-id header, or {@code null} to disable request ids
     * @param observers               notified after every proxied request
     * @param cors                    who owns CORS, or {@code null} to pass Rust's headers through
     * @param streamingExecutor       where streamed responses run (the caller closes it)
     * @param pollFirst               whether the event loop runs a buffered request's Rust handler itself up
     *                                to its first wait ({@code vespera.bridge.reactive-poll-first}): only for
     *                                handlers that neither compute for long nor block before it
     */
    public VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver,
                                       ReactivePrincipalResolver principalResolver,
                                       long maxBufferedRequestBytes,
                                       long maxBufferedResponseBytes,
                                       String requestIdHeader,
                                       List<DispatchObserver> observers,
                                       CorsHandling cors,
                                       VesperaStreamingExecutor streamingExecutor,
                                       boolean pollFirst) {
        this(appResolver, principalResolver, maxBufferedRequestBytes, maxBufferedResponseBytes,
                requestIdHeader, observers, cors, NATIVE, Schedulers.parallel(), streamingExecutor, pollFirst);
    }

    VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver,
                                ReactivePrincipalResolver principalResolver,
                                long maxBufferedRequestBytes,
                                long maxBufferedResponseBytes,
                                String requestIdHeader,
                                List<DispatchObserver> observers,
                                CorsHandling cors,
                                Transport transport,
                                Scheduler completionScheduler,
                                VesperaStreamingExecutor streamingExecutor) {
        this(appResolver, principalResolver, maxBufferedRequestBytes, maxBufferedResponseBytes,
                requestIdHeader, observers, cors, transport, completionScheduler, streamingExecutor, false);
    }

    VesperaReactiveProxyHandler(ReactiveAppNameResolver appResolver,
                                ReactivePrincipalResolver principalResolver,
                                long maxBufferedRequestBytes,
                                long maxBufferedResponseBytes,
                                String requestIdHeader,
                                List<DispatchObserver> observers,
                                CorsHandling cors,
                                Transport transport,
                                Scheduler completionScheduler,
                                VesperaStreamingExecutor streamingExecutor,
                                boolean pollFirst) {
        this.appResolver = Objects.requireNonNull(appResolver, "appResolver");
        // none() is a non-capturing lambda: one shared instance.
        this.principalResolver = principalResolver == ReactivePrincipalResolver.none() ? null : principalResolver;
        this.maxBufferedRequestBytes = Math.max(0, maxBufferedRequestBytes);
        this.maxBufferedResponseBytes = Math.max(0, maxBufferedResponseBytes);
        this.requestIdHeader = requestIdHeader == null || requestIdHeader.isBlank()
                ? null : requestIdHeader.trim();
        this.requestIdHeaderLower = this.requestIdHeader == null
                ? null : this.requestIdHeader.toLowerCase(Locale.ROOT);
        this.observers = observers == null ? List.of() : List.copyOf(observers);
        this.cors = cors;
        this.appSelectionHeader = appResolver.selectionHeaderName();
        this.appTags = new AppTags(appResolver instanceof ReactiveHeaderAppNameResolver header
                ? header.exposedApps() : null);
        this.transport = Objects.requireNonNull(transport, "transport");
        this.completionScheduler = Objects.requireNonNull(completionScheduler, "completionScheduler");
        this.streamingExecutor = Objects.requireNonNull(streamingExecutor, "streamingExecutor");
        this.pollFirst = pollFirst;
    }

    @Override
    public Mono<Void> handle(ServerWebExchange exchange) {
        ServerHttpRequest request = exchange.getRequest();
        String requestId = requestIdHeaderLower == null
                ? null : RequestIds.resolve(request.getHeaders().getFirst(requestIdHeaderLower));
        String method = request.getMethod().name();
        ProxyExchange px = new ProxyExchange(log, observers, appTags, method, requestId);
        ReactiveProxyResponse out = new ReactiveProxyResponse(
                exchange.getResponse(), requestIdHeader, requestId, cors);
        out.exchange = px;
        px.path = pathWithinApplication(request);
        out.applyDefaultRequestId();
        return new ReactiveProxyCall(this, exchange, out, px).assembled();
    }

    /**
     * The subscribed request (under its request-id MDC): resolve, check, then
     * dispatch or ask for the inputs still missing. Answers what
     * {@link ReactiveProxyCall#start} does; throws for an early rejection.
     */
    Mono<Void> dispatch(ReactiveProxyCall call) {
        ServerHttpRequest request = call.exchange.getRequest();
        ProxyExchange px = call.px;
        String method = px.method;
        px.app = resolveAppName(call.exchange, px);
        HttpHeaders requestHeaders = request.getHeaders();
        ReactiveHeaderSource headers = new ReactiveHeaderSource(
                request, appSelectionHeader, requestIdHeaderLower, px.requestId);
        call.headers = headers;
        call.webSocket = webSockets == null ? null : webSockets.asked(request, method);
        // Every Accept field line counts (RFC 9110 section 5.3), not just the first.
        int accept = call.webSocket != null ? 0
                : ReactiveAccept.classify(headers.received("accept"), requestHeaders);
        long declared = declaredLength(requestHeaders);
        call.streaming = !"HEAD".equals(method) && (accept & ReactiveAccept.STREAMING) != 0;
        // A bodyless GET that did not ask for a stream may still get one (an
        // SSE / NDJSON endpoint fetched with `Accept: */*`): buffered, it would
        // never be sent. It takes the header-first path too, buffering the body
        // in Java until it would wait (servlet DIRECT parity).
        call.implicitStreaming = !call.streaming
                && "GET".equals(method)
                && bodyless(requestHeaders, declared)
                && (accept & ReactiveAccept.MAY_STREAM) != 0;
        px.mode = call.streaming || call.implicitStreaming ? DispatchMode.STREAMING : DispatchMode.ASYNC;
        if (!transport.isInitialized()) {
            throw new ResponseStatusException(HttpStatus.SERVICE_UNAVAILABLE, ProxyErrors.NOT_INITIALIZED);
        }
        if (log.isDebugEnabled()) {
            log.debug("-> Rust  {} {} app={} mode={}", method, px.path, px.app, px.mode);
        }
        long cap = maxBufferedRequestBytes;
        if (cap > 0 && declared > cap) {
            throw ReactiveRequestBody.payloadTooLarge(declared, cap);
        }
        // Servlet parity: the declared body must leave room for the wire header
        // (VesperaWireCodec.MAX_FRAME_BODY), so its frame still fits a byte[].
        if (declared > VesperaWireCodec.MAX_FRAME_BODY) {
            throw ReactiveRequestBody.declaredAboveSingleArrayBound(declared, cap);
        }
        call.declared = declared;
        // A provably bodyless request (Content-Length: 0, or an HTTP/1.x request with
        // neither Content-Length nor Transfer-Encoding, see definitelyBodyless) never
        // subscribes to the body: there is none to read, nothing to recover or guard.
        // Otherwise a WebFilter (Spring Security's CsrfWebFilter) may have consumed a form
        // body through exchange.getFormData(): it is rebuilt from that; a consumed multipart
        // body cannot be rebuilt (500, never forwarded empty). The body buffers are
        // copied once, straight into the wire, and released right after the encode, or on
        // every other exit (an error, a principal failure, a cancel).
        return call.start(ReactiveFormBodySupport.definitelyBodyless(request, method, declared), principalResolver);
    }

    /** No request body: {@code Content-Length} absent or {@code 0}, no {@code Transfer-Encoding}. */
    static boolean bodyless(HttpHeaders headers) {
        return bodyless(headers, declaredLength(headers));
    }

    /** {@link #bodyless(HttpHeaders)} with the {@code Content-Length} already read. */
    static boolean bodyless(HttpHeaders headers, long declared) {
        return declared <= 0 && headers.getFirst(TRANSFER_ENCODING_LOWER) == null;
    }

    /** Lower-case header names: a lookup with one does not copy it (see {@link ReactiveHeaderAppNameResolver}). */
    static final String TRANSFER_ENCODING_LOWER = "transfer-encoding";
    static final String CONTENT_LENGTH_LOWER = "content-length";

    /**
     * {@code HttpHeaders#getContentLength()} with the lower-case name: the same value (the
     * field's first line, parsed as a {@code long}; {@code -1} when absent), without the copy
     * of the name every mixed-case lookup makes.
     */
    static long declaredLength(HttpHeaders headers) {
        String value = headers.getFirst(CONTENT_LENGTH_LOWER);
        return value != null ? Long.parseLong(value) : -1;
    }

    /** Who owns CORS ({@code vespera.bridge.cors}), or {@code null} when unset. */
    CorsHandling cors() {
        return cors;
    }

    private String resolveAppName(ServerWebExchange exchange, ProxyExchange px) {
        try {
            return appResolver.resolveAppName(exchange);
        } catch (UnknownAppException unknown) {
            // Reported as AppTags.UNKNOWN; the body never echoes the name.
            px.app = unknown.appName();
            throw new ResponseStatusException(HttpStatus.NOT_FOUND, VesperaProxyController.UNKNOWN_APP_MSG);
        }
    }

    /**
     * The request path relative to the application
     * ({@code spring.webflux.base-path} removed), raw (still percent-encoded),
     * without {@code ;} path parameters ({@code ;jsessionid=…}, matrix
     * variables — servlet parity, {@link PathParameters}); the bare
     * application root collapses to {@code "/"}.
     */
    static String pathWithinApplication(ServerHttpRequest request) {
        String path = PathParameters.strip(request.getPath().pathWithinApplication().value());
        return path.isEmpty() ? "/" : path;
    }

    /** The Java-side response cap still needed (0 when the native cap is at least as strict). */
    static long javaResponseCap(long cap) {
        return VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES.enforcesAtMost(cap) ? 0 : cap;
    }

    /** Write a complete buffered wire response. */
    static Mono<Void> writeBuffered(byte[] wire, ReactiveProxyResponse out, ProxyExchange px, long cap) {
        String method = px.method;
        int headerLen = VesperaWireCodec.readHeaderLength(wire);
        int bodyOff = 4 + headerLen;
        int bodyLen = wire.length - bodyOff;
        if (cap > 0 && bodyLen > cap) {
            // Rust answered in full and the answer is dropped here: the handler ran (the WARN
            // line says so for an unsafe method, like a wire flagged handler_ran).
            px.handlerRan = true;
            throw new ResponseStatusException(HttpStatus.INTERNAL_SERVER_ERROR,
                    "buffered response body exceeds vespera.bridge.max-buffered-response-bytes="
                            + cap + " (actual " + bodyLen + " bytes)");
        }
        HeaderPolicy.ResponseHeaderAccumulator acc = out.applyWireHeader(wire, 4, headerLen);
        px.markRustAnswered(acc.status);
        out.setContentLength(WireResponseWriter.bufferedContentLength(
                acc.status, method, bodyLen, acc.declaredContentLength()));
        int toWrite = WireResponseWriter.responsePermitsBody(acc.status, method) ? bodyLen : 0;
        return out.writeBody(wire, bodyOff, toWrite);
    }

    /**
     * Open the WebSocket the app has accepted with {@code wire}. The observers hear of the handshake,
     * as on the servlet proxy, not of how long the WebSocket was open.
     */
    Mono<Void> openWebSocket(ReactiveProxyCall call, byte[] wire) {
        int status = call.out.applyWireHeader(wire, 4, VesperaWireCodec.readHeaderLength(wire)).status;
        call.px.markRustAnswered(status);
        long longest = maxBufferedRequestBytes <= 0 ? Integer.MAX_VALUE : maxBufferedRequestBytes;
        return webSockets.open(call.exchange, call.webSocket, (int) Math.min(longest, Integer.MAX_VALUE),
                () -> call.px.complete(status, false));
    }

    /**
     * Response streaming: the blocking native symbol runs on
     * {@link #streamingExecutor}, its header and body go to a
     * {@link ReactiveStreamBody} (what is held, when it streams, backpressure,
     * memory). A saturated executor answers {@code 503} without dispatching, as
     * does one that drops the queued task unrun because no streaming thread
     * could start.
     *
     * <p>{@code implicit} (a bodyless GET that did not ask for a stream): a
     * saturated executor falls back to the buffered path instead of
     * {@code 503}, and an ordinary response keeps its {@code Content-Length}.
     *
     * @return the response write when the executor is saturated, else {@code null}: the stream writes
     */
    Mono<Void> stream(ReactiveProxyCall call, byte[] wire, boolean implicit) {
        VesperaStreamingExecutor.Reservation slot = streamingExecutor.tryReserve();
        if (slot == null) {
            return saturated(call, wire, implicit, null);
        }
        ReactiveStreamBody body = new ReactiveStreamBody(call, slot, wire, implicit,
                maxBufferedResponseBytes > 0
                        ? (int) Math.min(maxBufferedResponseBytes, IMPLICIT_BUFFER_BYTES) : IMPLICIT_BUFFER_BYTES);
        call.streaming(body);
        body.submit();
        return null;
    }

    /**
     * No streaming thread for this request: implicit streams buffer, explicit ones answer {@code 503}.
     *
     * @param reason the pool's refusal of an admitted stream (closed, no thread could start), for the
     *               WARN line; {@code null} when every slot is taken
     */
    Mono<Void> saturated(ReactiveProxyCall call, byte[] wire, boolean implicit, RejectedExecutionException reason) {
        if (implicit) {
            call.px.mode = DispatchMode.ASYNC;
            return call.buffered(wire);
        }
        throw new ResponseStatusException(HttpStatus.SERVICE_UNAVAILABLE, ProxyErrors.STREAMING_SATURATED, reason);
    }

    /**
     * The native streaming symbol failed after it started: normally a
     * {@link VesperaStreamAbortedException} (a panic or a body error after
     * the Rust header). Unwrapped again by {@link #fail}.
     */
    static final class StreamAbort extends RuntimeException {
        private static final long serialVersionUID = 1L;

        StreamAbort(IOException cause) {
            super(cause.getMessage(), cause, false, false);
        }

        @Override
        public synchronized IOException getCause() {
            return (IOException) super.getCause();
        }
    }

    /**
     * A {@link Error} ended the streamed body (thrown by the native dispatch, the
     * header callback or a body write). Wrapped because Reactor's operators
     * throw a JVM-fatal {@link Error} they are signalled instead of passing it
     * on, which would leave the writer unterminated; unwrapped again by
     * {@link #fail}.
     */
    static final class StreamFatal extends RuntimeException {
        private static final long serialVersionUID = 1L;

        StreamFatal(Error cause) {
            super(cause.toString(), cause, false, false);
        }

        @Override
        public synchronized Error getCause() {
            return (Error) super.getCause();
        }
    }

    /**
     * Handle a failed request. While the response is uncommitted it becomes a
     * {@link ProxyErrors}-shaped response ({@link ResponseStatusException} →
     * its status, a post-header stream abort → {@code 500}
     * {@link ProxyErrors#RUST_PANIC} / {@link ProxyErrors#STREAM_ABORTED},
     * anything else — a {@link StreamFatal} {@link Error} included — →
     * {@code 500}), with an applied Rust header discarded
     * first (its status and headers never reach the client). Once committed
     * the error propagates, so the server aborts the connection: the client
     * sees a truncated transfer, never a cleanly completed short body. A
     * caught Rust panic is flagged for observers either way (servlet parity,
     * see {@link ProxyErrors#writeStreamAbort}).
     */
    Mono<Void> fail(ReactiveProxyResponse out, ProxyExchange px, Throwable failure) {
        IOException aborted = failure instanceof StreamAbort streamAbort ? streamAbort.getCause() : null;
        boolean panic = aborted != null && VesperaStreamAbortedException.isPanic(aborted);
        if (panic) {
            out.markPanicked();
        }
        // The one WARN line of this request carries the cause.
        Throwable cause = aborted != null ? aborted
                : failure instanceof StreamFatal fatal ? fatal.getCause() : failure;
        if (out.response.isCommitted() || out.bodyEmitted()) {
            px.complete(out.status(), out.panicked(), cause);
            return Mono.error(cause);
        }
        int status;
        String message;
        if (aborted != null) {
            status = 500;
            message = panic ? ProxyErrors.RUST_PANIC : ProxyErrors.STREAM_ABORTED;
        } else if (failure instanceof ResponseStatusException rejected) {
            status = rejected.getStatusCode().value();
            message = rejected.getReason();
        } else {
            status = 500;
            message = ProxyErrors.GENERIC_FAILURE;
        }
        // Reported whether the error body was written or the write failed (the client is
        // gone): the failure still reaches the observers and the one WARN line.
        Mono<Void> written;
        try {
            // Inside the guard as well: restoring the pre-Rust headers allocates.
            out.discardRustOutput();
            written = out.writeError(status, message);
        } catch (RuntimeException | Error unwritable) {
            // The error body could not even be built (the failure that ended the request may
            // still hold: no memory): report the outcome, never leave the exchange unreported.
            px.complete(status, out.panicked(), cause);
            return Mono.error(cause);
        }
        return written.doFinally(signal -> px.complete(status, out.panicked(), cause));
    }

    /** 503 for a missing native symbol; the error is the cause of the request's one WARN line. */
    private static ResponseStatusException notInitialized(UnsatisfiedLinkError unlinked) {
        return new ResponseStatusException(
                HttpStatus.SERVICE_UNAVAILABLE, ProxyErrors.NOT_INITIALIZED, unlinked);
    }
}
