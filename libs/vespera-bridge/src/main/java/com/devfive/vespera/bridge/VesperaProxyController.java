package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.slf4j.MDC;
import org.springframework.http.HttpStatus;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RestController;
import org.springframework.web.context.request.async.DeferredResult;
import org.springframework.web.server.ResponseStatusException;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.List;
import java.util.Locale;
import java.util.Objects;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.concurrent.ForkJoinPool;
import java.util.function.BiConsumer;

/**
 * Catch-all proxy controller — autoconfigured by
 * {@link VesperaBridgeAutoConfiguration} when no user-supplied
 * {@code VesperaProxyController} bean is present (gated by
 * {@code vespera.bridge.controller-enabled}, default {@code true}).
 *
 * <p><strong>Endpoint contract:</strong> every URL published in
 * vespera's generated {@code openapi.json} is reachable through
 * Spring at the <strong>same URL</strong>.  No path prefix is
 * injected by this controller; routing transparently mirrors the
 * Rust router.
 *
 * <p>Per request, the controller delegates three decisions to the
 * configured strategies:
 *
 * <ol>
 *   <li>{@link AppNameResolver#resolveAppName(HttpServletRequest)}
 *       — which named Rust app should receive this request
 *       ({@code null} → default app).</li>
 *   <li>{@link DispatchModeResolver#resolveMode(HttpServletRequest)}
 *       — which {@link DispatchMode} JNI path to use.</li>
 *   <li>{@link PrincipalResolver#resolvePrincipal(HttpServletRequest)}
 *       — the trusted authenticated principal forwarded in the wire
 *       header's {@code "principal"} field (never client headers).</li>
 * </ol>
 *
 * <p>The autoconfigured defaults ({@link HeaderAppNameResolver} on
 * {@code X-Vespera-App} + {@link SmartDispatchModeResolver} since
 * 0.2.0) keep the proxy transparent for every payload size while
 * routing small bounded requests (safe, and since 0.10.0 unsafe) through the
 * direct-buffer fast path (DIRECT 2.2 µs / SYNC 3.2 µs vs streaming
 * 24.1 µs on a small {@code GET /health}).  Restore the pre-0.2.0
 * bidirectional default with
 * {@code vespera.bridge.dispatch-mode=bidirectional-streaming}, or
 * replace either bean to change the policy without subclassing this
 * controller.
 */
@RestController
public class VesperaProxyController {

    private static final Logger log =
            LoggerFactory.getLogger(VesperaProxyController.class);

    private final AppNameResolver appResolver;
    private final DispatchModeResolver modeResolver;
    private final PrincipalResolver principalResolver;
    private final Executor asyncResponseExecutor;
    /** Pre-dispatch admission for ASYNC requests, sized to {@link #asyncResponseExecutor}. */
    private final AsyncAdmission asyncAdmission;
    private final DirectModeDispatcher direct;
    /** The native calls of every mode {@link #direct} does not serve. */
    private final ProxyNatives natives;
    /** Tests only: a stand-in replaces the native library (see the seam constructor). */
    private final boolean nativeStandIn;
    private final long maxBufferedRequestBytes;
    private final long maxBufferedResponseBytes;
    /** Lower-case app-selection header stripped before forwarding, or {@code null}. */
    private final String appSelectionHeader;
    /** Request-id header (as configured), or {@code null} when request ids are disabled. */
    private final String requestIdHeader;
    /** {@link #requestIdHeader} lower-cased, as forwarded to Rust. */
    private final String requestIdHeaderLower;
    private final List<DispatchObserver> observers;
    /** Bounded app names for logs / metrics / {@link DispatchEvent}s. */
    private final AppTags appTags;
    /**
     * Set when the context starts closing on an embedded server
     * ({@link VesperaBridgeContextCloseCleanup}): from then on each proxied
     * request clears its thread's per-thread buffers when it ends.
     */
    private volatile boolean contextClosing;
    /** {@code Access-Control-*} de-duplication mode, or {@code null} (none). */
    private final CorsHandling cors;
    /** The autoconfiguration sets its own before the first request; {@code null}: no WebSockets. */
    ServletWebSockets webSockets;
    /** Whether {@link VesperaAsyncResponseBodyAdvice} runs in the context of the last ASYNC request. */
    private volatile VesperaAsyncResponseBodyAdvice.Registration asyncAdvice;

    /** Body of the proxy's own {@code 404} for an app outside {@code exposed-apps}. */
    static final String UNKNOWN_APP_MSG = "vespera app is not exposed by this proxy";

    /** SLF4J MDC key holding the request id while a request is dispatched. */
    public static final String MDC_REQUEST_ID = "requestId";

    static final long DEFAULT_MAX_BUFFERED_REQUEST_BYTES = 64L * 1024L * 1024L;
    static final long DEFAULT_MAX_BUFFERED_RESPONSE_BYTES = 64L * 1024L * 1024L;

    /**
     * Test seam (`null` in production): sees the request body the proxy hands
     * to the native call, with its dispatch mode, so a test can check the bytes
     * Rust would receive without a native library.
     */
    static volatile BiConsumer<DispatchMode, byte[]> nativeRequestTap;

    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver) {
        this(appResolver, modeResolver, ForkJoinPool.commonPool(), true,
                DEFAULT_MAX_BUFFERED_REQUEST_BYTES, DEFAULT_MAX_BUFFERED_RESPONSE_BYTES);
    }

    public VesperaProxyController(AppNameResolver appResolver,
                                    DispatchModeResolver modeResolver,
                                    Executor asyncResponseExecutor,
                                    boolean directRetryOnOverflow) {
        this(appResolver, modeResolver, asyncResponseExecutor, directRetryOnOverflow,
                DEFAULT_MAX_BUFFERED_REQUEST_BYTES, DEFAULT_MAX_BUFFERED_RESPONSE_BYTES);
    }

    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver,
                                   Executor asyncResponseExecutor,
                                   boolean directRetryOnOverflow,
                                   long maxBufferedRequestBytes) {
        this(appResolver, modeResolver, asyncResponseExecutor, directRetryOnOverflow,
                maxBufferedRequestBytes, DEFAULT_MAX_BUFFERED_RESPONSE_BYTES);
    }

    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver,
                                  Executor asyncResponseExecutor,
                                  boolean directRetryOnOverflow,
                                  long maxBufferedRequestBytes,
                                  long maxBufferedResponseBytes) {
        this(appResolver, modeResolver, asyncResponseExecutor, directRetryOnOverflow,
                maxBufferedRequestBytes, maxBufferedResponseBytes, null, List.of());
    }

    /**
     * Constructor with request ids and observers.
     *
     * @param requestIdHeader request-id header to read / generate / forward /
     *                        echo ({@code vespera.bridge.request-id.header}),
     *                        or {@code null} to disable request ids
     * @param observers       {@link DispatchObserver}s notified after every
     *                        proxied request
     */
    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver,
                                  Executor asyncResponseExecutor,
                                  boolean directRetryOnOverflow,
                                  long maxBufferedRequestBytes,
                                  long maxBufferedResponseBytes,
                                  String requestIdHeader,
                                  List<DispatchObserver> observers) {
        this(appResolver, modeResolver, asyncResponseExecutor, directRetryOnOverflow,
                maxBufferedRequestBytes, maxBufferedResponseBytes, requestIdHeader, observers, null);
    }

    /**
     * Constructor with CORS handling; forwards no principal.
     *
     * @param cors who owns CORS ({@code vespera.bridge.cors}); decides how
     *             Rust {@code Access-Control-*} response headers are merged
     *             with ones Spring already set, or {@code null} to pass them
     *             through unchanged
     */
    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver,
                                  Executor asyncResponseExecutor,
                                  boolean directRetryOnOverflow,
                                  long maxBufferedRequestBytes,
                                  long maxBufferedResponseBytes,
                                  String requestIdHeader,
                                  List<DispatchObserver> observers,
                                  CorsHandling cors) {
        this(appResolver, modeResolver, asyncResponseExecutor, directRetryOnOverflow,
                maxBufferedRequestBytes, maxBufferedResponseBytes, requestIdHeader, observers, cors,
                null);
    }

    /**
     * Full constructor (used by the autoconfiguration).
     *
     * @param principalResolver trusted principal forwarded to Rust
     *                          ({@code vespera.bridge.forward-principal}), or
     *                          {@code null} to forward none
     */
    public VesperaProxyController(AppNameResolver appResolver,
                                  DispatchModeResolver modeResolver,
                                  Executor asyncResponseExecutor,
                                  boolean directRetryOnOverflow,
                                  long maxBufferedRequestBytes,
                                  long maxBufferedResponseBytes,
                                  String requestIdHeader,
                                  List<DispatchObserver> observers,
                                  CorsHandling cors,
                                  PrincipalResolver principalResolver) {
        this(appResolver, modeResolver, asyncResponseExecutor, maxBufferedRequestBytes,
                maxBufferedResponseBytes, requestIdHeader, observers, cors, principalResolver,
                new DirectModeDispatcher(directRetryOnOverflow), false);
    }

    /**
     * Test seam ({@code ProxyAllocationBudgetTest}): {@code direct} stands in
     * for the native DIRECT dispatch and, with {@code nativeStandIn}, the
     * "native library loaded" check is skipped, so a request runs through the
     * real {@link #proxy} without a cdylib.
     */
    VesperaProxyController(AppNameResolver appResolver,
                           DispatchModeResolver modeResolver,
                           Executor asyncResponseExecutor,
                           long maxBufferedRequestBytes,
                           long maxBufferedResponseBytes,
                           String requestIdHeader,
                           List<DispatchObserver> observers,
                           CorsHandling cors,
                           PrincipalResolver principalResolver,
                           DirectModeDispatcher direct,
                           boolean nativeStandIn) {
        this(appResolver, modeResolver, asyncResponseExecutor, maxBufferedRequestBytes,
                maxBufferedResponseBytes, requestIdHeader, observers, cors, principalResolver, direct,
                ProxyNatives.JNI, nativeStandIn);
    }

    /** Test seam ({@code ServletProxyOracleTest}): {@code natives} stands in for the other modes' native calls. */
    VesperaProxyController(AppNameResolver appResolver,
                           DispatchModeResolver modeResolver,
                           Executor asyncResponseExecutor,
                           long maxBufferedRequestBytes,
                           long maxBufferedResponseBytes,
                           String requestIdHeader,
                           List<DispatchObserver> observers,
                           CorsHandling cors,
                           PrincipalResolver principalResolver,
                           DirectModeDispatcher direct,
                           ProxyNatives natives,
                           boolean nativeStandIn) {
        this.nativeStandIn = nativeStandIn;
        this.natives = natives;
        this.principalResolver = principalResolver == null ? PrincipalResolver.none() : principalResolver;
        this.cors = cors;
        this.requestIdHeader = requestIdHeader == null || requestIdHeader.isBlank()
                ? null : requestIdHeader.trim();
        this.requestIdHeaderLower = this.requestIdHeader == null
                ? null : this.requestIdHeader.toLowerCase(Locale.ROOT);
        this.observers = observers == null ? List.of() : List.copyOf(observers);
        this.appResolver = Objects.requireNonNull(appResolver, "appResolver");
        this.modeResolver = Objects.requireNonNull(modeResolver, "modeResolver");
        this.asyncResponseExecutor = Objects.requireNonNull(asyncResponseExecutor, "asyncResponseExecutor");
        this.asyncAdmission = AsyncAdmission.of(asyncResponseExecutor);
        this.direct = direct;
        this.maxBufferedRequestBytes = Math.max(0, maxBufferedRequestBytes);
        this.webSockets = new ServletWebSockets(List.of(), maxBufferedRequestBytes);
        this.maxBufferedResponseBytes = Math.max(0, maxBufferedResponseBytes);
        direct.maxBufferedResponseBytes = this.maxBufferedResponseBytes;
        direct.natives = natives;
        this.appSelectionHeader = appResolver.selectionHeaderName();
        this.appTags = AppTags.forResolver(appResolver);
    }

    @RequestMapping("/**")
    public Object proxy(HttpServletRequest request,
                        HttpServletResponse servletResponse) throws IOException {
        return proxy(request, servletResponse, false);
    }

    /**
     * {@link #proxy(HttpServletRequest, HttpServletResponse)} for
     * {@link VesperaProxyHandlerAdapter}: {@code containerResponse} is the
     * response the {@code DispatcherServlet} got, not Spring's lifecycle
     * wrapper around it, so the proxy's own wrapper reports write failures as
     * that wrapper would ({@link ProxyOutputStream}) and a direct-buffer body
     * can reach a Servlet 6.1 container stream without a copy.
     */
    Object proxyContainerResponse(HttpServletRequest request,
            HttpServletResponse containerResponse) throws IOException {
        return proxy(request, containerResponse, true);
    }

    private Object proxy(HttpServletRequest request, HttpServletResponse servletResponse,
            boolean containerResponse) throws IOException {
        final String requestId = requestIdHeader == null
                ? null : resolveRequestId(request.getHeader(requestIdHeader));
        final ProxyServletResponse response =
                new ProxyServletResponse(servletResponse, requestIdHeader, requestId, cors);
        response.rawResponse = containerResponse;
        response.containerMayCompress = containerMayCompress;
        final ProxyHeaderSource exchange = new ProxyHeaderSource(
                log, observers, appTags, request, appSelectionHeader, requestIdHeaderLower, requestId);
        response.exchange = exchange;
        // Restored (not removed) afterwards: a filter that put its own id
        // logs with it after chain.doFilter.
        final String previousMdcId = requestId == null ? null : MDC.get(MDC_REQUEST_ID);
        if (requestId != null) {
            MDC.put(MDC_REQUEST_ID, requestId);
        }
        try {
            Object result = dispatch(request, response, exchange);
            if (result == null) {
                exchange.complete(response.getStatus(), response.panicked());
            }
            return result;
        } catch (RuntimeException failure) {
            failWith(response, exchange, failure);
            return null;
        } catch (UnsatisfiedLinkError unlinked) {
            // A native symbol is missing: the library was never loaded (or
            // predates this bridge). Answer 503 instead of escaping as an Error;
            // the error rides along as the cause of the one WARN line.
            failWith(response, exchange, new ResponseStatusException(
                    HttpStatus.SERVICE_UNAVAILABLE, ProxyErrors.NOT_INITIALIZED, unlinked));
            return null;
        } catch (IOException failure) {
            // Before anything was dispatched only the request body can fail.
            int ended = exchange.reachedRust ? 0 : ProxyRequestBody.endedByContainer(failure, response);
            if (ended != 0) {
                // The client's doing, so no WARN; the container ends the request.
                log.debug("request body of {} {} could not be read", exchange.method, exchange.path, failure);
                exchange.complete(ended, false);
                throw failure;
            }
            if (!exchange.reachedRust && !response.isCommitted()) {
                failWith(response, exchange, failure);
                return null;
            }
            exchange.complete(response.isCommitted() ? response.getStatus() : 500,
                    response.panicked(), failure);
            throw failure;
        } catch (Error fatal) {
            // OutOfMemoryError (heap, or direct memory), StackOverflowError,
            // LinkageError...: nothing is answered here (the container does
            // that), but the request is still reported once — its WARN line
            // and the observers — before the Error goes on.
            exchange.complete(response.isCommitted() ? response.getStatus() : 500,
                    response.panicked(), fatal);
            throw fatal;
        } finally {
            // Pooled header arrays the response borrowed go back to this
            // thread's pool; a no-op when it borrowed none (ASYNC, a virtual thread).
            response.returnWrittenStorage();
            if (requestId != null) {
                ProxyExchange.restoreMdc(previousMdcId);
            }
            if (contextClosing) {
                VesperaBridge.clearCurrentThreadBuffers();
            }
        }
    }

    /**
     * Write a proxy-side failure ({@link ResponseStatusException} -> its
     * status, anything else -> {@code 500}) as a {@link ProxyErrors} plain-text
     * response; a failure after the response was committed cannot be
     * rewritten and is rethrown.
     */
    private static <E extends Exception> void failWith(
            ProxyServletResponse response, ProxyExchange exchange, E failure) throws IOException, E {
        int status;
        String message;
        if (failure instanceof ResponseStatusException rejected) {
            status = rejected.getStatusCode().value();
            message = rejected.getReason();
        } else {
            // The client gets a generic body plus the request id header to
            // correlate; the details (message, stack) ride along as the cause
            // of the exchange's single WARN line.
            status = 500;
            message = ProxyErrors.describe(failure);
        }
        response.applyDefaultRequestId();
        boolean written;
        try {
            written = ProxyErrors.write(response, status, message);
        } catch (IOException | RuntimeException clientGone) {
            // Writing the error failed (client disconnected, or the response
            // stream cannot be had: IllegalStateException when a filter already
            // took the writer): still report the request — the sibling catches
            // of proxy() never see an exception thrown from another catch
            // clause, so without this no observer and no WARN line would run.
            exchange.complete(response.isCommitted() ? response.getStatus() : status,
                    response.panicked(), failure);
            throw clientGone;
        }
        if (!written) {
            exchange.complete(response.getStatus(), response.panicked(), failure);
            throw failure;
        }
        exchange.complete(status, response.panicked(), failure);
    }

    /**
     * Whether the servlet container may compress responses: a DIRECT body
     * larger than the response buffer is then not handed to it as a direct
     * {@code ByteBuffer} (see {@link ProxyServletResponse#writeDirectBody}). Set
     * once by the autoconfiguration, before the first request.
     */
    void containerMayCompress(boolean mayCompress) {
        this.containerMayCompress = mayCompress;
    }

    private boolean containerMayCompress;

    /**
     * Whether {@link #proxy} provably never returns an async result: the
     * resolver is exactly a built-in one, neither of which chooses
     * {@link DispatchMode#ASYNC} (see {@link VesperaProxyHandlerAdapter}).
     */
    boolean neverAsync() {
        Class<?> type = modeResolver.getClass();
        return type == SmartDispatchModeResolver.class
                || type == BidirectionalStreamingDispatchModeResolver.class;
    }

    /** Called once the context starts closing (embedded server; see {@link #contextClosing}). */
    void markContextClosing() {
        contextClosing = true;
    }

    /**
     * The client's request id when it is a sane token (1-128 visible ASCII
     * characters), else a fresh random UUID.
     */
    static String resolveRequestId(String incoming) {
        return RequestIds.resolve(incoming);
    }

    static boolean isValidRequestId(String value) {
        return RequestIds.isValid(value);
    }

    /** The routing + dispatch body of {@link #proxy}; {@code null} once the response is written. */
    private Object dispatch(HttpServletRequest request, ProxyServletResponse response,
            ProxyHeaderSource exchange) throws IOException {
        // Exactly the built-in class: a subclass may override
        // resolveMode(HttpServletRequest), which the package-private fast
        // path below would bypass. The built-in resolver gets the shape
        // directly; only a custom resolver needs it as a request attribute.
        final SmartDispatchModeResolver smartResolver =
                modeResolver.getClass() == SmartDispatchModeResolver.class
                        ? (SmartDispatchModeResolver) modeResolver : null;
        final RequestShape shape = smartResolver != null
                ? RequestShape.fresh(request) : RequestShape.capture(request);
        // Path RELATIVE to the servlet context: a Spring app deployed under
        // a non-root context (e.g. server.servlet.context-path=/api) must
        // still forward `/health` — not `/api/health` — so the Rust router
        // sees exactly the URL published in the generated openapi.json.
        // Recorded before the app is resolved: an unknown-app 404 still
        // reports its path (DispatchEvent.path is never null).
        final String path = pathWithinApplication(request);
        exchange.path = path;
        final String appName = resolveAppName(request, exchange);
        // Before the mode is resolved: a throwing DispatchModeResolver's 500
        // is still reported under the selected app.
        exchange.app = appName;
        // Computed once per request, shared by the resolver and the dispatch.
        final boolean virtualThread = VesperaDirectBufferPool.currentThreadIsVirtual();
        final DispatchMode mode = smartResolver != null
                ? smartResolver.resolveMode(request, shape, virtualThread)
                : modeResolver.resolveMode(request);
        final String method = exchange.method;
        final String query = Objects.toString(request.getQueryString(), "");
        // Adaptive DIRECT-overflow avoidance: a route that overflowed the
        // pooled direct buffer before is streamed up front instead of paying
        // the overflow (whole response stashed natively, then streamed)
        // again. `shouldAvoidDirect` is a single volatile read until
        // the first overflow is recorded, so non-overflowing apps pay nothing.
        final DispatchMode effectiveMode = formSafeMode(effectiveMode(
                mode,
                mode == DispatchMode.DIRECT
                        && direct.shouldAvoidDirect(appName, method, path, query)),
                request);

        exchange.mode = effectiveMode;
        if (!nativeStandIn && !VesperaBridge.isInitialized()) {
            // No native library: every native call would throw
            // UnsatisfiedLinkError. Fail cleanly before touching the body.
            throw new ResponseStatusException(
                    HttpStatus.SERVICE_UNAVAILABLE, ProxyErrors.NOT_INITIALIZED);
        }
        if (log.isDebugEnabled()) {
            log.debug("-> Rust  {} {} app={} mode={}", method, path, appName, effectiveMode);
        }
        if (effectiveMode != DispatchMode.ASYNC) {
            // ASYNC answers with a ResponseEntity; its builder adds the id.
            response.applyDefaultRequestId();
        }
        if (webSockets != null && webSockets.asked(request, shape) && webSockets.serve(request, response, exchange,
                VesperaBridge.encodeRequestHeader(appName, method, path, query,
                        forwardedHeaders(request, null, exchange)))) {
            return null;
        }

        // For bidirectional streaming, pass the servlet InputStream
        // straight through — DO NOT pre-read it.  For every other
        // mode, materialise the body bytes here (replaces Spring's
        // @RequestBody, which we cannot use because it would consume
        // the InputStream and leave the bidirectional path empty).
        if (effectiveMode == DispatchMode.BIDIRECTIONAL_STREAMING) {
            InputStream requestBody = streamingRequestBody(request, shape);
            if (nativeRequestTap != null) {
                requestBody = new ByteArrayInputStream(
                        recordNativeRequest(effectiveMode, requestBody.readAllBytes()));
            }
            exchange.reachedRust = true;
            // With a Transfer-Encoding a Content-Length means nothing (RFC 9112 6.3).
            dispatchBidirectional(response, exchange, appName, method, path, query,
                    forwardedHeaders(request, null, exchange), new GatedRequestInputStream(
                            requestBody, shape.transferEncodingPresent ? -1 : shape.contentLength));
            return null;
        }
        // Every other mode materialises the REQUEST body (STREAMING only
        // streams the response), so all of them honour the same
        // vespera.bridge.max-buffered-request-bytes cap.
        byte[] body = null;
        if ((effectiveMode != DispatchMode.DIRECT || !virtualThread) && nativeRequestTap == null
                && ProxyRequestBody.singleCopy(request, shape, maxBufferedRequestBytes,
                        smartResolver != null ? smartResolver.maxSyncBytes()
                                : SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES)) {
            try {
                if (effectiveMode == DispatchMode.DIRECT) {
                    // Read straight into the pooled direct request buffer, behind
                    // the wire header: no body-sized array (a virtual thread has
                    // no pooled buffers and takes the array path below).
                    direct.dispatch(response, appName, method, path, query,
                            forwardedHeaders(request, null, exchange), null,
                            new DirectRequestBody(request, shape, maxBufferedRequestBytes, exchange),
                            Boolean.FALSE, exchange);
                    return null;
                }
                // A declared, gated length: read the servlet stream straight into
                // the wire request (one array, no body-sized copy).
                byte[] wireReq = ProxyRequestBody.encodeWithBody(appName, method, path, query,
                        forwardedHeaders(request, null, exchange), request, shape, maxBufferedRequestBytes);
                exchange.reachedRust = true;
                return dispatchWire(effectiveMode, request, response, exchange, method, wireReq,
                        virtualThread);
            } catch (ProxyRequestBody.LongerBody longer) {
                // A filter's body, longer than declared: sent again with its own length.
                body = longer.body;
            }
        }
        if (body == null) {
            body = recordNativeRequest(effectiveMode,
                    ProxyRequestBody.readBody(request, shape, maxBufferedRequestBytes));
        }
        final VesperaBridge.HeaderSource headers = forwardedHeaders(
                request, forwardedContentLength(shape, body), exchange);
        exchange.reachedRust = true;
        if (effectiveMode == DispatchMode.DIRECT) {
            dispatchDirectMode(response, appName, method, path, query, headers, body,
                    Boolean.valueOf(virtualThread), exchange);
            return null;
        }
        return dispatchWire(effectiveMode, request, response, exchange, method,
                VesperaBridge.encodeRequest(appName, method, path, query, headers, body),
                virtualThread);
    }

    /** SYNC / ASYNC / STREAMING dispatch of an encoded wire request. */
    private Object dispatchWire(DispatchMode mode, HttpServletRequest request,
            ProxyServletResponse response, ProxyExchange exchange, String method, byte[] wireReq,
            boolean virtualThread) throws IOException {
        switch (mode) {
            case ASYNC:
                // The answer is written by VesperaAsyncResponseBodyAdvice.
                VesperaAsyncResponseBodyAdvice.markProxied(request, response);
                VesperaAsyncResponseBodyAdvice.Registration known = asyncAdvice;
                VesperaAsyncResponseBodyAdvice.Registration advice =
                        VesperaAsyncResponseBodyAdvice.registration(request, known);
                if (advice != known) {
                    asyncAdvice = advice;
                }
                response.startAsync(advice.everywhere());
                return dispatchAsyncFlow(wireReq, method, response, exchange);
            case STREAMING:
                // Status and headers commit through the header callback before
                // the first body byte.
                DirectModeDispatcher.StreamSink sink =
                        new DirectModeDispatcher.StreamSink(natives, response, method, wireReq, null, null);
                DirectModeDispatcher.streamHeaderFirst(response, exchange, sink, sink);
                return null;
            case SYNC:
            default:
                dispatchSyncWire(natives, response, method, wireReq, maxBufferedResponseBytes, virtualThread);
                return null;
        }
    }

    /** Hands {@code body} to the {@link #nativeRequestTap} seam, when a test installed one. */
    private static byte[] recordNativeRequest(DispatchMode mode, byte[] body) {
        BiConsumer<DispatchMode, byte[]> tap = nativeRequestTap;
        if (tap != null) {
            tap.accept(mode, body);
        }
        return body;
    }

    /**
     * Resolve the target app; an {@link UnknownAppException} (an app outside
     * {@code vespera.bridge.exposed-apps}) becomes {@code 404} before anything
     * is dispatched.
     */
    private String resolveAppName(HttpServletRequest request, ProxyExchange exchange) {
        try {
            return appResolver.resolveAppName(request);
        } catch (UnknownAppException unknown) {
            // Reported as AppTags.UNKNOWN (never verbatim: client-controlled).
            exchange.app = unknown.appName();
            // Fixed body: the app name is client-controlled, so the 404 neither
            // echoes it nor tells exposed and unexposed-but-registered apps apart.
            throw new ProxyRejection(HttpStatus.NOT_FOUND, UNKNOWN_APP_MSG);
        }
    }

    /**
     * A form-urlencoded body may already have been consumed into request
     * parameters by the servlet stack (see {@link FormBodySupport}); the
     * bidirectional path would forward that drained stream as an empty body,
     * so such requests buffer the (small) request body and stream only the
     * response.
     */
    static DispatchMode formSafeMode(DispatchMode mode, HttpServletRequest request) {
        return mode == DispatchMode.BIDIRECTIONAL_STREAMING && FormBodySupport.isFormUrlEncoded(request)
                ? DispatchMode.STREAMING
                : mode;
    }

    /**
     * The {@code content-length} to forward when the buffered body differs
     * from the declared length (a consumed form body rebuilt from parameters),
     * else {@code null} to forward the client's header unchanged.
     */
    static String forwardedContentLength(RequestShape shape, byte[] body) {
        return shape.contentLength >= 0 && body.length != shape.contentLength
                ? Integer.toString(body.length)
                : null;
    }

    /**
     * Request headers forwarded to Rust: the {@link HeaderPolicy} filter,
     * minus the app-selection header ({@code excludedHeader}, lower-case, may be
     * {@code null}), with {@code content-length} replaced when
     * {@code contentLength} is non-null.
     */
    static VesperaBridge.HeaderSource requestHeaders(
            HttpServletRequest request, String excludedHeader, String contentLength) {
        return new ProxyHeaderSource(request, excludedHeader, contentLength, null, null, null);
    }

    /**
     * {@link #requestHeaders} plus this controller's request-id header, the
     * client address and the {@link PrincipalResolver}'s trusted principal.
     */
    private VesperaBridge.HeaderSource forwardedHeaders(
            HttpServletRequest request, String contentLength, ProxyHeaderSource exchange) {
        return exchange.forward(contentLength, principalResolver.resolvePrincipal(request));
    }

    /**
     * Resolve the request path RELATIVE to the application so a Spring app
     * deployed under a non-root context
     * ({@code server.servlet.context-path=/api}) or behind a prefix-mapped
     * {@code DispatcherServlet} ({@code spring.mvc.servlet.path=/v1}) still
     * forwards the URL the Rust router and the generated
     * {@code openapi.json} know — {@code /api/health} on the wire becomes
     * {@code /health}; {@code ;jsessionid=...} path parameters are dropped.
     * A request to the bare application root collapses to {@code "/"} (see
     * {@link RequestPaths}).
     *
     * <p>Package-private so unit tests can verify it directly with
     * {@code MockHttpServletRequest}.
     */
    static String pathWithinApplication(HttpServletRequest request) {
        return RequestPaths.pathWithinApplication(request);
    }

    static DispatchMode effectiveMode(DispatchMode mode, boolean avoidDirect) {
        return mode == DispatchMode.DIRECT && avoidDirect ? DispatchMode.STREAMING : mode;
    }

    /**
     * The servlet request stream handed to {@code BIDIRECTIONAL_STREAMING},
     * after checking that a multipart body was not already consumed (see
     * {@link MultipartBodySupport}; for a chunked one that shows only while it
     * is read, {@link GatedRequestInputStream#rejection}).
     */
    static InputStream streamingRequestBody(HttpServletRequest request, RequestShape shape)
            throws IOException {
        InputStream in = request.getInputStream();
        MultipartBodySupport.rejectIfConsumed(request, shape, in);
        return MultipartBodySupport.watch(request, shape, in);
    }

    /**
     * Synchronous dispatch — writes the wire response straight to the
     * servlet response (status + headers via {@link WireHeaderReader},
     * then the body region written directly from the wire array).  This
     * drops both the body-sized {@code Arrays.copyOfRange} and the
     * {@code ResponseEntity<byte[]>} object that the prior
     * {@code buildResponseEntityFromWire} path allocated per response.
     * Mirrors {@link #dispatchDirectMode}; the async path returns a
     * {@code ResponseEntity} instead ({@code buildAsyncResponseEntityFromWire},
     * Spring async completion) whose body is a zero-copy
     * {@code InputStreamResource} view over the wire body.
     */
    static void dispatchSync(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body) throws IOException {
        dispatchSyncWire(ProxyNatives.JNI, response, method,
                VesperaBridge.encodeRequest(appName, method, path, query, headers, body), 0,
                VesperaDirectBufferPool.currentThreadIsVirtual());
    }

    private static void dispatchSyncWire(ProxyNatives natives, HttpServletResponse response, String method,
            byte[] wireReq, long maxBufferedResponseBytes, boolean virtualThread) throws IOException {
        // Parks (instead of pinning the carrier) on a virtual thread.
        byte[] wireResp = natives.sync(wireReq, virtualThread);
        rejectOversizedBufferedResponse(wireResp, javaResponseCap(maxBufferedResponseBytes), response);
        WireResponseWriter.writeWireResponse(wireResp, response, method);
    }

    /**
     * The cap the Java side must still enforce after a buffered dispatch:
     * {@code 0} (none) when the native buffered-response cap is known to be
     * at least as strict — the autoconfiguration forwards
     * {@code vespera.bridge.max-buffered-response-bytes} to the native side,
     * which then stops collecting the body before it is allocated and answers
     * {@code 500} itself — else {@code cap} as a fallback check (a controller
     * built by hand, or a native cap that could not be aligned).
     */
    static long javaResponseCap(long cap) {
        return VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES.enforcesAtMost(cap) ? 0 : cap;
    }

    /**
     * Fallback buffered-response cap: {@code 500} (a server-side limit on
     * what the handler produced — the same status the native cap answers),
     * never the request-size status {@code 413}.
     */
    static void rejectOversizedBufferedResponse(byte[] wireResp, long maxBufferedResponseBytes,
            HttpServletResponse response) {
        try {
            rejectOversizedBufferedResponse(wireResp, maxBufferedResponseBytes);
        } catch (ResponseStatusException overCap) {
            // The handler ran and its response is dropped here: flagged
            // handler_ran, so the WARN for an unsafe method says "do not retry
            // blindly".
            ProxyServletResponse.markHandlerRan(response);
            throw overCap;
        }
    }

    /** The cap check itself: throws the {@code 500} for a body above {@code maxBufferedResponseBytes}. */
    static void rejectOversizedBufferedResponse(byte[] wireResp, long maxBufferedResponseBytes) {
        long cap = Math.max(0, maxBufferedResponseBytes);
        if (cap <= 0) {
            return;
        }
        int headerLen = VesperaWireCodec.readHeaderLength(wireResp);
        long bodyLen = (long) wireResp.length - 4L - headerLen;
        if (bodyLen > cap) {
            throw new ResponseStatusException(
                    HttpStatus.INTERNAL_SERVER_ERROR,
                    "buffered response body exceeds vespera.bridge.max-buffered-response-bytes="
                            + cap + " (actual " + bodyLen + " bytes); use streaming dispatch");
        }
    }


    /**
     * ASYNC dispatch: the native future completes on a Tokio worker, the
     * response entity is built on {@link #asyncResponseExecutor} (with the
     * request id in the MDC), and the outcome is reported once — by the
     * entity, or by Spring's async timeout ({@code 503}) when the request
     * timed out first.
     *
     * <p>Cancel-on-disconnect: when the servlet async request ends before the
     * native result (Spring async timeout, or a container-reported error such
     * as the client disconnecting), the native future is cancelled, which
     * aborts the Rust handler and frees its in-flight slot instead of letting
     * it run to completion for a response nobody can receive.
     */
    private DeferredResult<ResponseEntity<?>> dispatchAsyncFlow(
            byte[] wireReq, String method, ProxyServletResponse response, ProxyExchange exchange) {
        final long cap = javaResponseCap(maxBufferedResponseBytes);
        // Admission BEFORE the handler runs: a refused request (the response
        // executor has no room for its completion) is answered 503 without
        // reaching Rust, so no side effect is ever followed by a discarded
        // response. The permit is then owned by awaitNative, which releases it
        // when the dispatch settles.
        if (!asyncAdmission.tryAcquire()) {
            return AsyncProxyResponses.refused(response, exchange);
        }
        CompletableFuture<byte[]> nativeResult;
        try {
            nativeResult = natives.async(wireReq);
        } catch (Throwable failure) {
            // An Error (OutOfMemoryError, LinkageError, ...) releases the
            // permit too: no native result will ever settle it.
            asyncAdmission.release();
            throw failure;
        }
        // The response entity is built on the ASYNC executor (AbortPolicy, NOT
        // CallerRunsPolicy: under saturation the heavy wire build must NOT run on
        // the thread that completed the native future — a Rust Tokio worker, and
        // stealing it degrades native dispatch throughput, the documented "no
        // heavy continuations on Tokio workers" contract). An executor refusal
        // after admission is built on the completing thread instead of dropping
        // the executed response (see AsyncProxyResponses.buildOn).
        return AsyncProxyResponses.awaitNative(nativeResult, asyncResponseExecutor,
                asyncAdmission, response, exchange, method, cap);
    }

    /**
     * Bidirectional streaming — both request body (from
     * {@code request.getInputStream()}) and response body (to
     * {@code response.getOutputStream()}) flow chunk-by-chunk.
     * 1 GiB ↔ 1 GiB transfers run in {@code O(chunk_size)} RAM on
     * both Rust and JVM sides.
     *
     * <p>The Rust request producer can be detached while still parked in
     * {@code read()} (bounded join); the gate {@code requestBody} keeps it off
     * the servlet stream once the dispatch returned.
     */
    private void dispatchBidirectional(
            ProxyServletResponse response, ProxyExchange exchange,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, GatedRequestInputStream requestBody) throws IOException {
        DirectModeDispatcher.StreamSink sink = new DirectModeDispatcher.StreamSink(natives, response, method,
                VesperaBridge.encodeRequestHeader(appName, method, path, query, headers), requestBody, null);
        streamBidirectional(sink, response, requestBody, exchange, sink);
    }

    static void streamBidirectional(DirectModeDispatcher.HeaderFirstStream stream,
            ProxyServletResponse response, GatedRequestInputStream requestBody, ProxyExchange exchange)
            throws IOException {
        streamBidirectional(stream, response, requestBody, exchange, null);
    }

    /**
     * Run the bidirectional {@code stream}, then flush. A failure after the Rust
     * header was applied (a panic, a body error) is answered as the proxy's
     * {@code 500} once the request body is detached, and the exchange is completed
     * with that failure as its cause (the one WARN line carries it). When the
     * response is already committed the failure is rethrown, and the caller's
     * catch completes the exchange with it. A failure of {@code header}
     * (nullable) is attached to the abort as a suppressed exception.
     */
    static void streamBidirectional(DirectModeDispatcher.HeaderFirstStream stream,
            ProxyServletResponse response, GatedRequestInputStream requestBody, ProxyExchange exchange,
            DirectModeDispatcher.HeaderFailures header) throws IOException {
        IOException aborted = null;
        boolean detached;
        try {
            stream.run();
        } catch (IOException failure) {
            // Failed after the Rust header was applied (panic, body error):
            // answered below once the request body is detached.
            if (header != null) {
                header.suppressInto(failure);
            }
            aborted = failure;
        } finally {
            detached = detachRequestBody(requestBody, response);
        }
        RuntimeException rejection = requestBody.rejection();
        if (rejection != null && !response.isCommitted()) {
            // Whatever the handler made of the body that failed under it.
            throw rejection;
        }
        if (aborted == null) {
            response.getOutputStream().flush();
            return;
        }
        if (!ProxyErrors.writeStreamAbort(response, aborted, detached)) {
            throw aborted;
        }
        exchange.complete(response.getStatus(), response.panicked(), aborted);
    }

    /**
     * Close the request-body gate after the native dispatch returned.  When
     * a detached producer is still inside a servlet {@code read}, the stream
     * position is unknown, so the connection must not be reused: send
     * {@code Connection: close} if the response is not committed yet.  If it
     * already is, this is best-effort only — the container sees the
     * in-flight read finish on its own (the gate returns {@code -1} to every
     * later read, so the producer never touches the servlet stream again).
     * Returns whether a read was still in flight.
     */
    static boolean detachRequestBody(
            GatedRequestInputStream requestBody, ProxyServletResponse response) {
        if (!requestBody.detach()) {
            return false;
        }
        if (!response.isCommitted()) {
            response.closeConnection();
        } else {
            log.debug("request-body read still in flight after a committed bidirectional "
                    + "response; the connection may not be closed proactively");
        }
        return true;
    }

    /** Whether a recorded DIRECT overflow makes this route stream up front (tests). */
    boolean avoidsDirect(String appName, String method, String path, String query) {
        return direct.shouldAvoidDirect(appName, method, path, query);
    }

    /**
     * {@link DispatchMode#DIRECT} for any method: {@link DirectModeDispatcher}
     * runs the handler exactly once. Its pooled path keeps a response that
     * overflows the pooled buffer in the native stash and fetches it into a
     * grown buffer or streams it from there (any method); a stash that cannot
     * take it answers a complete {@code 500} flagged {@code handler_ran}; the
     * legacy re-dispatch it falls back to without a stash handle is only
     * allowed for safe methods ({@link DirectModeDispatcher#shouldRetry}), so
     * an unsafe request is never re-run — it gets an explicit {@code 500}
     * (also flagged {@code handler_ran}) instead.
     */
    void dispatchDirectMode(
            HttpServletResponse response,
            String appName, String method, String path, String query,
            VesperaBridge.HeaderSource headers, byte[] body,
            Boolean currentThreadIsVirtual, ProxyExchange exchange) throws IOException {
        direct.dispatch(response, appName, method, path, query, headers, body,
                currentThreadIsVirtual, exchange);
    }
}
