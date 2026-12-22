package com.devfive.vespera.bridge;

import org.reactivestreams.Publisher;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.slf4j.MDC;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferLimitException;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebHandler;
import reactor.core.publisher.Flux;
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
 *       {@code vespera.async.maxInFlight} slot;</li>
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
 * {@code boundedElastic}), bridged with backpressure through
 * {@link DataBufferUtils#outputStreamPublisher}: each stream occupies one
 * streaming thread while it runs, and a client disconnect stops the Rust
 * stream at its next write. When every streaming thread is busy and the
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
 * still working on the header; a disconnect stops it at its next write. A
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

    /**
     * Buffer size handed to {@code DataBufferUtils.outputStreamPublisher}: its
     * {@code BufferedOutputStream} passes every write of at least this size
     * straight through, so the gates' writes (already held and coalesced) are
     * copied once, into their {@code DataBuffer}, and no chunk-sized array is
     * allocated per stream. Each write becomes one buffer when it is made, as a
     * flush made it before: no buffer is ever held back longer.
     */
    static final int PUBLISHER_BUFFER_BYTES = 1;

    /** Body bytes an implicitly streamed GET holds back for a {@code Content-Length} before streaming. */
    static final int IMPLICIT_BUFFER_BYTES = 1024 * 1024;

    /** Native seam: the real {@link VesperaBridge} natives, or a test fake. */
    interface Transport {
        boolean isInitialized();

        /** Non-blocking dispatch; the future always completes with a wire response. */
        CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest);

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
                return VesperaBridge.dispatch(wireRequest);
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
    final ReactivePrincipalResolver principalResolver;
    /** Whether no principal is forwarded ({@link ReactivePrincipalResolver#none()}): no principal stage. */
    private final boolean noPrincipal;
    final long maxBufferedRequestBytes;
    final long maxBufferedResponseBytes;
    /** Request-id header as configured, or {@code null} when disabled. */
    private final String requestIdHeader;
    /** {@link #requestIdHeader} lower-cased, as forwarded to Rust. */
    final String requestIdHeaderLower;
    private final List<DispatchObserver> observers;
    private final CorsHandling cors;
    final String appSelectionHeader;
    private final AppTags appTags;
    final Transport transport;
    /** Where the buffered response is written once the native future completed (off the Tokio worker). */
    final Scheduler completionScheduler;
    /** Where the blocking native streaming dispatch runs. */
    private final VesperaStreamingExecutor streamingExecutor;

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
                requestIdHeader, observers, cors, NATIVE, Schedulers.parallel(), streamingExecutor);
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
        this.appResolver = Objects.requireNonNull(appResolver, "appResolver");
        this.principalResolver = principalResolver == null ? ReactivePrincipalResolver.none() : principalResolver;
        // none() is a non-capturing lambda: one shared instance.
        this.noPrincipal = this.principalResolver == ReactivePrincipalResolver.none();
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
        ReactiveProxyCall call = new ReactiveProxyCall(this, exchange, out, px, method);
        Mono<Void> flow;
        String previousMdcId = requestId == null ? null : MDC.get(VesperaProxyController.MDC_REQUEST_ID);
        if (requestId != null) {
            MDC.put(VesperaProxyController.MDC_REQUEST_ID, requestId);
        }
        try {
            flow = dispatch(call);
        } catch (RuntimeException failure) {
            flow = Mono.error(failure);
        } finally {
            if (requestId != null) {
                ProxyExchange.restoreMdc(previousMdcId);
            }
        }
        // onErrorResume: fail(); doOnCancel: the client went away (499), and a
        // buffered dispatch still pending in Rust is cancelled (ReactiveProxyCall#run).
        return flow.onErrorResume(call.fn()).doOnCancel(call);
    }

    /** Resolve, read the body, dispatch; throws synchronously for early rejections. */
    private Mono<Void> dispatch(ReactiveProxyCall call) {
        ServerHttpRequest request = call.request;
        ProxyExchange px = call.px;
        String method = call.method;
        call.appName = resolveAppName(call.exchange, px);
        HttpHeaders requestHeaders = request.getHeaders();
        // Every Accept field line counts (RFC 9110 section 5.3), not just the first.
        int accept = ReactiveAccept.classify(requestHeaders);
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
            log.debug("-> Rust  {} {} app={} mode={}", method, px.path, call.appName, px.mode);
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
        String rawQuery = request.getURI().getRawQuery();
        call.query = rawQuery == null ? "" : rawQuery;
        call.declared = declared;
        // A provably bodyless request (Content-Length: 0, or a safe HTTP/1.x request with
        // neither Content-Length nor Transfer-Encoding — the servlet RequestShape rule) never
        // subscribes to the body: there is none to read, nothing to recover or guard.
        // Otherwise a WebFilter (Spring Security's CsrfWebFilter) may have consumed a form
        // body through exchange.getFormData(): it is rebuilt from that; a consumed multipart
        // body cannot be rebuilt (500, never forwarded empty). The joined body buffer is
        // copied once, straight into the wire, and released right after the encode, or on
        // every other exit (an error, a principal failure, a cancel).
        return call.start(ReactiveFormBodySupport.definitelyBodyless(request, method, declared), !noPrincipal);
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
            String app = appResolver.resolveAppName(exchange);
            px.app = app;
            return app;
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

    /** Write a complete buffered wire response; {@code onSuccess} reports the outcome. */
    static Mono<Void> writeBuffered(byte[] wire, ReactiveProxyResponse out, ProxyExchange px,
            String method, long cap, Consumer<Object> onSuccess) {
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
        // out.status() is acc.status (applyWireHeader set it).
        return out.writeBody(wire, bodyOff, toWrite).doOnSuccess(onSuccess);
    }

    /**
     * Response streaming: the blocking native symbol runs on
     * {@link #streamingExecutor}; its {@code OutputStream} is bridged to the
     * response with backpressure (a write blocks until the client demands
     * more). The Rust header arrives before the first body byte, while the
     * response is still uncommitted. A saturated executor answers {@code 503}
     * without dispatching, as does one that drops the queued task unrun
     * because no streaming thread could start.
     *
     * <p>{@code implicit} (a bodyless GET that did not ask for a stream): a
     * saturated executor falls back to the buffered path instead of
     * {@code 503}, and the body is held in Java ({@link SpillingGate}) so an
     * ordinary response keeps its {@code Content-Length}; it starts streaming
     * as soon as the Rust body would wait (the native flush hint), grows past
     * {@code min(maxBufferedResponseBytes, }{@value #IMPLICIT_BUFFER_BYTES}{@code )} bytes; a Rust
     * event / NDJSON {@code Content-Type} gets the explicit stream's hold
     * (no {@code Content-Length}).
     *
     * <p>Memory: {@code outputStreamPublisher} gets a {@value #PUBLISHER_BUFFER_BYTES}-byte
     * buffer, so it neither allocates a chunk-sized array per stream nor copies
     * a write twice; the gates already hold and coalesce, and Rust coalesces
     * ready frames, so each gate write becomes one buffer of at most
     * {@value #STREAM_CHUNK_BYTES} bytes (larger writes are split). With
     * reactor-netty's {@code sendGroups} prefetch of 32 groups, a stream whose
     * client stops reading holds at most about 33 such buffers (~2.1 MiB) before
     * the Rust write blocks.
     */
    Mono<Void> stream(ReactiveProxyCall call, byte[] wire, boolean implicit) {
        ReactiveProxyResponse out = call.out;
        ProxyExchange px = call.px;
        String method = call.method;
        VesperaStreamingExecutor.Reservation slot = streamingExecutor.tryReserve();
        if (slot == null) {
            return saturated(call, wire, implicit);
        }
        ServerHttpResponse response = out.response;
        long cap = maxBufferedResponseBytes > 0
                ? Math.min(maxBufferedResponseBytes, IMPLICIT_BUFFER_BYTES) : IMPLICIT_BUFFER_BYTES;
        Publisher<DataBuffer> body = DataBufferUtils.outputStreamPublisher(sink -> {
            // The pool dropped the queued task unrun (no thread could start) and ran
            // it only to fail this body: saturation handling (onErrorResume below).
            slot.throwIfRejected();
            ChunkedSink chunks = null;
            try {
                // Allocated inside the try: an OutOfMemoryError here must end
                // the body like any other Error (see the catch below).
                chunks = new ChunkedSink(sink);
                BodyGate gate = implicit ? new SpillingGate(chunks, out, method, (int) cap) : new BodyGate(chunks);
                // Only a task that runs reaches Rust: one cancelled while queued never sets this.
                px.reachedRust = true;
                transport.dispatchStreaming(wire, headerBytes -> ProxyExchange.withMdc(px.requestId, () -> {
                    int headerLen = VesperaWireCodec.readHeaderLength(headerBytes);
                    HeaderPolicy.ResponseHeaderAccumulator acc = out.applyWireHeader(headerBytes, 4, headerLen, true);
                    gate.onHeader(acc, method);
                    px.markRustAnswered(acc.status);
                    return null;
                }), gate);
                gate.finish();
            } catch (IOException failure) {
                Error sinkFatal = chunks == null ? null : chunks.fatal;
                if (sinkFatal != null) {
                    // A body write died of an Error inside the native call. The
                    // native side cleared it and reported a plain abort: bring
                    // the Error back, as if it had been thrown here.
                    slot.rethrowAfterRun(sinkFatal);
                    throw new StreamFatal(sinkFatal);
                }
                throw new StreamAbort(failure);
            } catch (Error fatal) {
                // outputStreamPublisher only catches Exception: an Error (Netty's
                // OutOfDirectMemoryError from a body write, ...) would leave this thread
                // with the subscriber never terminated — the exchange would hang and no
                // observer would run. The unchecked wrapper terminates the body (fail()
                // answers 500 or aborts the connection); the Error itself is rethrown on
                // this streaming thread once the publisher has signalled it.
                slot.rethrowAfterRun(fatal);
                throw new StreamFatal(fatal);
            }
        }, response.bufferFactory(), slot, PUBLISHER_BUFFER_BYTES);
        // Marks the body as delivered before any later failure reaches fail(): a buffer that
        // was emitted (flushed) is committed even while the response has not reported it yet.
        Flux<DataBuffer> emitted = Flux.from(body).doOnNext(buffer -> out.markBodyEmitted());
        // Only an implicit stream needs the wire again (its saturation fallback buffers it).
        byte[] fallbackWire = implicit ? wire : null;
        // One flush group per buffer; a group nobody subscribes (queued behind a
        // slow client when the write is cancelled or fails) releases its buffer.
        ReactiveBodyGroups groups = new ReactiveBodyGroups();
        return response.writeAndFlushWith(emitted.map(groups::group)
                        // The writer stops taking groups exactly when it cancels this
                        // subscription (the client is gone) or the body fails; it then
                        // drops its queued groups. Not tied to the write Mono: a writer
                        // may complete that before it reads the body.
                        .doOnCancel(groups::close)
                        .doOnError(failure -> groups.close()))
                .doOnSuccess(ignored -> px.complete(out.status(), out.panicked()))
                // Cancelled / failed before the pool ran the task (never
                // submitted, or still queued): free the slot and drop the
                // task, so a disconnected client never reaches Rust.
                .doFinally(signal -> slot.cancel())
                // Refused by the pool before Rust ran (closed, or no thread
                // could start; the slot is already free): saturation handling.
                .onErrorResume(failure -> failure instanceof RejectedExecutionException && slot.wasRejected(),
                        failure -> saturated(call, fallbackWire, implicit));
    }

    /** No streaming thread for this request: implicit streams buffer, explicit ones answer {@code 503}. */
    private Mono<Void> saturated(ReactiveProxyCall call, byte[] wire, boolean implicit) {
        if (implicit) {
            call.px.mode = DispatchMode.ASYNC;
            return call.buffered(wire);
        }
        call.px.reachedRust = false;
        return Mono.error(new ResponseStatusException(HttpStatus.SERVICE_UNAVAILABLE,
                ProxyErrors.STREAMING_SATURATED));
    }

    /**
     * The native streaming symbol failed after it started: normally a
     * {@link VesperaStreamAbortedException} (a panic or a body error after
     * the Rust header). Unchecked so it can leave the
     * {@code outputStreamPublisher} body; unwrapped again by {@link #fail}.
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
     * header callback or a body write). Unchecked so that
     * {@code outputStreamPublisher}, which only catches {@link Exception},
     * terminates its subscriber; unwrapped again by {@link #fail}.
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

    /**
     * The publisher-side end of a streamed body: splits a write larger than
     * {@value #STREAM_CHUNK_BYTES} bytes into pieces of at most that size, so
     * every buffer the publisher emits (one per write, see
     * {@link #PUBLISHER_BUFFER_BYTES}) and every buffer queued ahead of a slow
     * client is bounded by it. No copy: each piece is written from the
     * caller's array. Used by one streaming thread at a time.
     */
    static final class ChunkedSink extends OutputStream {
        private final OutputStream sink;
        /**
         * The first {@link Error} a write or flush died of (Netty's
         * {@code OutOfDirectMemoryError} allocating a body buffer, ...). The
         * native side calls this stream, clears whatever it throws and reports
         * a plain stream abort, so the Error is kept here for the caller.
         */
        Error fatal;

        ChunkedSink(OutputStream sink) {
            this.sink = sink;
        }

        private Error remember(Error error) {
            if (fatal == null) {
                fatal = error;
            }
            return error;
        }

        @Override
        public void write(int b) throws IOException {
            try {
                sink.write(b);
            } catch (Error error) {
                throw remember(error);
            }
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            try {
                while (len > STREAM_CHUNK_BYTES) {
                    sink.write(b, off, STREAM_CHUNK_BYTES);
                    off += STREAM_CHUNK_BYTES;
                    len -= STREAM_CHUNK_BYTES;
                }
                if (len > 0) {
                    sink.write(b, off, len);
                }
            } catch (Error error) {
                throw remember(error);
            }
        }

        @Override
        public void flush() throws IOException {
            try {
                sink.flush();
            } catch (Error error) {
                throw remember(error);
            }
        }

        @Override
        public void close() throws IOException {
            sink.close();
        }
    }

    /**
     * The explicit-stream body: drops body writes once the Rust header forbids
     * a body ({@code 204}, {@code 304}, ...) and holds the first body bytes
     * back until the native flush hint (the Rust body would wait), more than
     * {@value #STREAM_CHUNK_BYTES} bytes, or the end of the body. Without the
     * hold, a body that fails before its first flush hint would still reach
     * the client: {@code outputStreamPublisher} flushes its own buffer when
     * the failed handler leaves it, which commits Rust's status and headers
     * before {@link #fail} can answer the proxy {@code 500}. Used by one
     * streaming thread at a time.
     */
    static class BodyGate extends OutputStream {
        final OutputStream delegate;
        volatile boolean permitsBody = true;
        /** Whether body bytes are still held back ({@code false} = pass-through). */
        private boolean holding = true;
        /** Held body bytes, allocated on the first held write. */
        private HeldBytes pending;

        BodyGate(OutputStream delegate) {
            this.delegate = delegate;
        }

        void permit(boolean permitsBody) {
            this.permitsBody = permitsBody;
        }

        /** The Rust header was applied to the response (before any body byte). */
        void onHeader(HeaderPolicy.ResponseHeaderAccumulator acc, String method) {
            permit(WireResponseWriter.responsePermitsBody(acc.status, method));
        }

        /** Whether body bytes are still held back (test hook). */
        boolean pending() {
            return holding;
        }

        private void release() throws IOException {
            HeldBytes bytes = pending;
            pending = null;
            holding = false;
            writeHeld(bytes, delegate);
        }

        /** The native dispatch returned normally: the body is complete. */
        void finish() throws IOException {
            release();
        }

        @Override
        public void write(int b) throws IOException {
            write(new byte[] {(byte) b}, 0, 1);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (!permitsBody || len <= 0) {
                return;
            }
            if (!holding) {
                delegate.write(b, off, len);
                return;
            }
            pending = hold(pending, b, off, len, STREAM_CHUNK_BYTES, MIN_HOLD_BYTES);
            if (pending == null) {
                // Past the limit: release what was held, then this write.
                holding = false;
                delegate.write(b, off, len);
            }
        }

        /** Smallest hold buffer (a first write below it leaves room for the next ones). */
        static final int MIN_HOLD_BYTES = 256;

        /**
         * Append {@code b[off, off+len)} to {@code held} (allocated lazily,
         * sized to the first write or to {@code capacity}, whichever is
         * larger), or return {@code null} — after writing
         * the earlier held bytes to {@link #delegate}, with this write NOT
         * appended — when the held total would exceed {@code limit}: the
         * caller then writes {@code b} straight through (no copy of a large
         * first write into the hold buffer).
         */
        final HeldBytes hold(HeldBytes held, byte[] b, int off, int len, int limit, int capacity)
                throws IOException {
            int size = held == null ? 0 : held.size();
            if ((long) size + len > limit) {
                writeHeld(held, delegate);
                return null;
            }
            if (held == null) {
                held = new HeldBytes(Math.max(len, capacity));
            }
            held.write(b, off, len);
            return held;
        }

        /** Write held bytes without the {@code toByteArray()} copy. */
        static void writeHeld(java.io.ByteArrayOutputStream held, OutputStream to) throws IOException {
            if (held != null && held.size() > 0) {
                held.writeTo(to);
            }
        }

        @Override
        public void flush() throws IOException {
            release();
            delegate.flush();
        }

        @Override
        public void close() throws IOException {
            delegate.close();
        }
    }

    /** A gate's held body bytes: a {@code ByteArrayOutputStream} that reports its capacity. */
    static final class HeldBytes extends java.io.ByteArrayOutputStream {
        HeldBytes(int capacity) {
            super(capacity);
        }

        int capacity() {
            return buf.length;
        }
    }

    /**
     * The implicit-streaming body ({@link #stream} with {@code implicit}):
     * holds the body back so a complete in-memory response is written once
     * with its {@code Content-Length}, like the buffered path, and switches
     * to pass-through ("spills") as soon as the response is a stream: the
     * native flush hint (the Rust body is about to wait — never sent for an
     * in-memory body) or more than {@code limit} bytes. An event / NDJSON
     * {@code Content-Type} gets the explicit stream's {@link BodyGate} hold
     * instead: held up to {@value #STREAM_CHUNK_BYTES} bytes, released on the
     * flush hint, past that limit or at the end of the body, never with a
     * {@code Content-Length} — so a stream that fails before its first flush
     * hint is still answered with the proxy {@code 500}, whatever the client's
     * {@code Accept}. Used by one streaming thread at a time.
     */
    static final class SpillingGate extends BodyGate {
        private final ReactiveProxyResponse out;
        private final String method;
        /** Hold limit: {@code limit}, or {@value #STREAM_CHUNK_BYTES} for a stream {@code Content-Type}. */
        private int limit;
        /** Whether the Rust {@code Content-Type} is an event / NDJSON stream (no {@code Content-Length}). */
        private boolean streamType;
        private HeaderPolicy.ResponseHeaderAccumulator acc;
        /** Whether the body is still held back ({@code false} once spilled). */
        private boolean holding = true;
        /** Held body bytes, allocated on the first held write. */
        private HeldBytes held;
        /**
         * Initial size of the hold buffer: the Rust {@code Content-Length} when it is declared and
         * fits the hold limit, so a body that arrives in several writes is copied into a buffer of
         * its final size instead of one doubled from {@value BodyGate#MIN_HOLD_BYTES} bytes.
         */
        private int holdCapacity = MIN_HOLD_BYTES;

        SpillingGate(OutputStream delegate, ReactiveProxyResponse out, String method, int limit) {
            super(delegate);
            this.out = out;
            this.method = method;
            this.limit = Math.max(0, limit);
        }

        @Override
        void onHeader(HeaderPolicy.ResponseHeaderAccumulator acc, String method) {
            super.onHeader(acc, method);
            this.acc = acc;
            for (int i = 0, n = acc.size(); i < n; i++) {
                if (acc.name(i).equalsIgnoreCase(HttpHeaders.CONTENT_TYPE)
                        && SmartDispatchModeResolver.isStreamingMediaType(acc.value(i))) {
                    // A stream: hold like the explicit BodyGate (nothing is held yet).
                    streamType = true;
                    limit = STREAM_CHUNK_BYTES;
                    return;
                }
            }
            long declared = acc.declaredContentLength();
            if (declared > MIN_HOLD_BYTES && declared <= limit) {
                holdCapacity = (int) declared;
            }
        }

        /** Capacity of the hold buffer, {@code -1} while nothing is held (test hook). */
        int heldCapacity() {
            HeldBytes bytes = held;
            return bytes == null ? -1 : bytes.capacity();
        }

        /** Whether the body is still held back (test hook). */
        boolean holding() {
            return holding;
        }

        /** The base gate's hold is unused here: report this gate's own state. */
        @Override
        boolean pending() {
            return holding;
        }

        private void spill() throws IOException {
            HeldBytes bytes = held;
            held = null;
            holding = false;
            writeHeld(bytes, delegate);
        }

        @Override
        public void write(int b) throws IOException {
            write(new byte[] {(byte) b}, 0, 1);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            if (!permitsBody || len <= 0) {
                return;
            }
            if (!holding) {
                delegate.write(b, off, len);
                return;
            }
            held = hold(held, b, off, len, limit, holdCapacity);
            if (held == null) {
                // Past the limit: spilled what was held, now this write.
                holding = false;
                delegate.write(b, off, len);
            }
        }

        @Override
        public void flush() throws IOException {
            // The native flush hint: the Rust body would wait — a stream.
            spill();
            delegate.flush();
        }

        @Override
        void finish() throws IOException {
            if (!holding) {
                return;
            }
            HeldBytes bytes = held;
            held = null;
            holding = false;
            int size = bytes == null ? 0 : bytes.size();
            if (acc != null && !streamType) {
                out.setContentLength(WireResponseWriter.bufferedContentLength(
                        acc.status, method, size, acc.declaredContentLength()));
            }
            writeHeld(bytes, delegate);
        }
    }
}
