package com.devfive.vespera.bridge;

import org.springframework.boot.context.properties.ConfigurationProperties;
import org.springframework.boot.context.properties.NestedConfigurationProperty;

import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.function.UnaryOperator;

/**
 * Properties for the autoconfigured vespera-bridge defaults.
 * Prefix: {@code vespera.bridge}.
 *
 * <p>Defaults are tuned for the "transparent wrapping" use-case:
 * routes published in vespera's {@code openapi.json} are reachable
 * at the same URLs through Spring, with no app-selection prefix or
 * mode-selection prefix.  Override individual properties to tweak
 * the defaults, or register a custom
 * {@link AppNameResolver} / {@link DispatchModeResolver} bean to
 * fully replace the resolver logic.
 *
 * <pre>{@code
 * vespera:
 *   bridge:
 *     app-header: X-My-App        # override the default header name
 *     exposed-apps: [admin]       # apps the client-controlled app header may select
 *     controller-enabled: false   # disable our controller (BYO controller)
 *     include-patterns: [/api/**] # paths the proxy owns (default /**)
 *     exclude-patterns: [/api/internal/**] # left to Spring MVC (handlers, static resources, 404)
 *     direct-retry-on-overflow: false # surface DIRECT overflow instead of retrying
 *     max-buffered-request-bytes: 10485760 # cap SYNC/ASYNC/DIRECT/STREAMING request buffering
 *     max-buffered-response-bytes: 67108864 # cap SYNC heap-buffered response bodies
 *     clear-threadlocals-after-request: false # clear per-thread buffers after each proxied request
 *     library-name: my_app        # auto-run VesperaBridge.init("my_app") at startup
 *     shutdown-on-close: false    # shut the native runtime down on context close (irreversible)
 *     shutdown-timeout: 10s
 *     springdoc:                  # needs springdoc-openapi on the classpath
 *       mode: group               # group (own Swagger UI entry) | merge (into springdoc's document)
 *       spec-path: /openapi.json  # the Rust app's vespera!(spec_url = ...)
 *     request-id:
 *       enabled: true             # read / generate, forward, echo and MDC the request id
 *       header: X-Request-Id
 *     websocket:                  # needs the feature `ws` of vespera
 *       allowed-origins: []       # pages that may open one besides the server's own; "*" for all
 *     reactive-streaming:         # WebFlux only: pool of streamed (SSE / NDJSON) responses
 *       max-threads: 0            # 0 = 10 x CPUs
 *       max-queued: 100           # beyond threads + queue: 503 for explicit stream Accept
 *     reactive-poll-first: false  # WebFlux only: run handlers on the event loop up to their first wait
 *     native:                     # Rust-side knobs, applied before the first dispatch
 *       worker-threads: 8
 *       max-blocking-threads: 256
 *       max-request-bytes: 67108864
 *       max-streaming-request-bytes: 0
 *       max-buffered-response-bytes: 268435456
 *       dispatch-timeout: 30s
 *       async-max-in-flight: 4096
 * }</pre>
 */
@ConfigurationProperties(prefix = "vespera.bridge")
public class VesperaBridgeProperties {

    /**
     * HTTP request header inspected by the default {@link HeaderAppNameResolver} (WebFlux:
     * {@link ReactiveHeaderAppNameResolver}) to pick the target app for multi-app routing.
     * Default: {@code X-Vespera-App}.  When the header is absent on a given request, that
     * request is routed to the default app registered via {@code register_app}.
     */
    private String appHeader = "X-Vespera-App";

    /**
     * App names a request may select through {@link #appHeader} (the
     * {@code _default} app is always selectable).  <strong>Security:</strong>
     * the header is client-controlled — while this property is absent ({@code null})
     * any client can route any URL into any registered app (e.g. {@code GET /users} with
     * {@code X-Vespera-App: admin}), bypassing path-based Spring Security
     * rules, and the proxy logs a one-time WARN on the first non-default
     * selection.  When set, any other app name is answered with {@code 404}
     * without dispatching.  A value that names no app (an empty list, or only
     * blank entries such as {@code ${ADMIN_APPS:}} unset) fails startup, and so does
     * an entry Rust would never accept as an app name (after ASCII trimming).  Only the
     * default {@link HeaderAppNameResolver} /
     * {@link ReactiveHeaderAppNameResolver} honours it; a custom resolver
     * enforces its own policy.
     */
    private List<String> exposedApps;

    /**
     * When {@code true} (default), Spring Boot autoconfigures {@link VesperaProxyController}
     * (servlet) or {@link VesperaReactiveProxyHandler} (WebFlux) as a catch-all proxy.  Set to
     * {@code false} when you want to provide your own controller — the {@link VesperaBridge}
     * native methods remain available for direct use either way.
     */
    private boolean controllerEnabled = true;

    /**
     * Who answers CORS for proxied requests: {@code rust} (default — CORS
     * preflights are routed to the Rust router, whose
     * {@code Access-Control-*} headers win) or {@code spring} (Spring MVC /
     * Spring Security / a WebFlux {@code CorsWebFilter} answer preflights;
     * Rust's duplicates are dropped). See
     * {@link CorsHandling}.
     */
    private CorsHandling cors = CorsHandling.RUST;

    /**
     * Dispatch-mode policy for the autoconfigured servlet proxy (the WebFlux
     * proxy always dispatches asynchronously and ignores it).
     *
     * <ul>
     *   <li>{@code smart} (default since 0.2.0) — a request whose
     *       {@code Accept} asks for {@code text/event-stream},
     *       {@code application/x-ndjson} or {@code application/stream+json}
     *       is response-streamed first ({@code STREAMING}, or bidirectional
     *       past its size gate). Otherwise small bounded safe
     *       requests (Content-Length absent/bodyless or &le; 1 MiB;
     *       GET/HEAD/OPTIONS) take the pooled
     *       direct-buffer path, skipping JNI array copies and
     *       per-request stream setup, except on a virtual thread, where
     *       they stream the response instead (the pooled buffers bind to
     *       the virtual thread; the parking SYNC alternative needs a custom
     *       resolver); small unsafe requests
     *       (POST/PUT/PATCH/DELETE) take DIRECT too since 0.10.0
     *       (heap-buffered SYNC on a virtual thread); everything else
     *       falls back to bidirectional streaming.  Measured 2.2 µs
     *       (DIRECT) / 3.2 µs (SYNC) vs 24.1 µs (bidirectional) on
     *       a small {@code GET /health} round-trip.  Trade-offs:
     *       a DIRECT response that overflows the pooled buffer
     *       ({@code vespera.direct.maxBufferBytes}, default 4 MiB) is
     *       kept on the Rust side and fetched into a grown buffer, or
     *       streamed from there beyond the cap; the handler runs once
     *       (only the rare stash-less fallback re-runs it, and only for a
     *       safe request: an unsafe one is answered {@code 500} flagged
     *       {@code handler_ran} instead); SYNC fully buffers
     *       the response on the JVM heap.</li>
     *   <li>{@code bidirectional-streaming} — opt-out, restores the
     *       pre-0.2.0 default: every request that may carry a body
     *       streams both ways; safe for any payload size; the
     *       uniform per-request cost is ~24 µs even on small
     *       JSON-RPC payloads.</li>
     * </ul>
     */
    private String dispatchMode = "smart";

    /**
     * Whether the Spring proxy may re-dispatch a DIRECT response-buffer
     * overflow for safe methods when the overflow stash cannot be used.
     * Normally an overflowing response is kept on the Rust side and
     * fetched into a grown buffer (or streamed from there beyond the
     * pool cap) without re-running the handler, so this only matters for
     * that rare stash-less fallback: {@code true} (default) re-runs the
     * Rust handler through response streaming; {@code false} surfaces
     * {@link VesperaBridge.BufferTooSmallException} as a 500 instead,
     * avoiding any automatic double execution.
     */
    private boolean directRetryOnOverflow = true;

    /**
     * Whether the autoconfigured {@link ServletPrincipalResolver} forwards the
     * authenticated servlet principal ({@code HttpServletRequest#getUserPrincipal()},
     * plus Spring Security authorities; in WebFlux the
     * {@link ExchangePrincipalResolver} forwards
     * {@code ServerWebExchange#getPrincipal()}) to Rust in the trusted wire
     * {@code principal} field, where handlers extract
     * {@code vespera::inprocess::Principal}.  Default {@code true}: the value
     * comes from the container's / Spring Security's authentication, never
     * from client headers, and unauthenticated requests forward nothing.  Set
     * {@code false} to forward no principal.  A custom
     * {@link PrincipalResolver} bean replaces the default either way.
     */
    private boolean forwardPrincipal = true;

    /**
     * Servlet proxy only: whether the {@code multipartResolver} bean (Spring
     * Boot's {@code StandardServletMultipartResolver} or your own) is wrapped
     * in a {@link VesperaProxyMultipartResolver}, so {@code DispatcherServlet}
     * does not parse multipart requests the Vespera proxy handles — their raw
     * body (and boundary) reach the Rust {@code Multipart} extractor
     * byte-for-byte, and {@code spring.servlet.multipart.max-file-size} /
     * {@code max-request-size} do not apply to them.  Spring controllers keep
     * normal multipart handling.  Default {@code true}; {@code false} restores
     * Spring's parsing for every request (proxied multipart requests are then
     * answered {@code 500}, their body having been consumed).
     */
    private boolean multipartPassthrough = true;

    /**
     * Servlet proxy only: whether the proxy's handler method is called
     * directly by {@link VesperaProxyHandlerAdapter} instead of through
     * {@code RequestMappingHandlerAdapter} (about thirty fewer objects per
     * request).  Takes effect only where it is provably equivalent (exactly
     * {@link VesperaProxyController} with a built-in dispatch-mode resolver,
     * no applicable {@code @ControllerAdvice} {@code @ModelAttribute}
     * methods, default handler-adapter cache / session settings); mapping,
     * interceptors, CORS, exception handling and filters are unchanged.
     * Default {@code true}; {@code false} always uses the handler-method
     * adapter.
     */
    private boolean fastHandlerAdapter = true;

    /**
     * Servlet proxy only: whether the servlet container may compress responses
     * (gzip).  A DIRECT response body normally goes to the container as a
     * direct {@code ByteBuffer} (Servlet 6.1, no copy); Tomcat's compression
     * filter, however, copies every direct chunk into a fresh array, so with
     * compression on a body larger than the response buffer would allocate
     * about its own size per response.  When {@code true}, such bodies are
     * copied through the proxy's per-thread scratch instead (no allocation);
     * bodies that fit the response buffer still go straight to the container.
     * Unset (the default) follows {@code server.compression.enabled}; set it
     * to {@code true} when compression is configured on the container itself
     * (a WAR deployment, a customizer).
     */
    private Boolean containerCompression;

    /**
     * Maximum request-body bytes the Spring proxy may buffer for
     * SYNC/ASYNC/DIRECT/STREAMING dispatch modes, and the WebFlux proxy, which
     * always aggregates the request body ({@code 413} when exceeded).  The
     * conservative default is 64 MiB so a custom resolver cannot accidentally route an
     * unknown-length upload into a heap-buffered mode and grow toward the JVM array ceiling.
     * Set {@code 0} explicitly to remove the configured cap. Even then the
     * proxy keeps a built-in bound (64 MiB) on a body whose length is unknown
     * (chunked, no {@code Content-Length}), and refuses a declared length
     * above the single-array ceiling, answering {@code 413} for both: a
     * {@code 0} is not unlimited for those bodies. Bidirectional streaming is
     * exempt because it does not fully buffer the request body.
     */
    private long maxBufferedRequestBytes = VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES;

    /**
     * Maximum response-body bytes the Spring proxy will serve from the
     * heap-buffered SYNC / ASYNC paths. Default 64 MiB keeps SmartDispatch's
     * small unsafe fast path bounded; set {@code 0} to restore unlimited
     * buffering. Forwarded to the native buffered-response cap (unless
     * {@code vespera.bridge.native.max-buffered-response-bytes} or the
     * {@code vespera.limits.maxBufferedResponseBytes} system property /
     * {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} variable sets it), so Rust
     * rejects an oversized response with {@code 500} before buffering it.
     * Large/unknown downloads should use streaming modes.
     */
    private long maxBufferedResponseBytes = VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES;

    /**
     * Thread count for the autoconfigured {@code vesperaBridgeAsyncResponseExecutor}
     * — the JVM-side pool that parses the ASYNC wire response off the native
     * completion thread.  Default {@code 0} preserves the historical sizing
     * ({@code Math.max(2, Math.min(4, availableProcessors()))}).  Set a positive
     * value to override the cap for high-concurrency async dispatch; the value
     * is clamped to at least {@code 1}.
     */
    private int asyncPoolSize = 0;

    /**
     * When true, an autoconfigured servlet filter clears vespera's per-thread
     * direct/header/scratch buffers in a {@code finally} block after every
     * request. Default false keeps hot servlet threads pooled for throughput;
     * enable for containers/redeploy setups where idle worker threads outlive
     * the Spring context and ThreadLocal retention is more important than reuse.
     */
    private boolean clearThreadlocalsAfterRequest = false;

    /**
     * Rust-side runtime knobs forwarded to {@link VesperaBridge}'s
     * {@code configure*} methods when the autoconfiguration starts.  Unset
     * values leave the native defaults (or sysprop/env overrides) in place.
     */
    private final Native nativeSettings = new Native();

    /**
     * Native library (Cargo crate) name the autoconfiguration initialises
     * with {@link VesperaBridge#init(String)} when the application has not
     * done so itself. {@code null} (default) leaves initialisation to the
     * application.
     */
    private String libraryName;

    /**
     * Whether closing the Spring context also shuts the native runtime down
     * ({@link VesperaBridge#shutdown}). Default {@code false}: the shutdown is
     * irreversible for the JVM (the native library cannot be reloaded), so it
     * only applies when the autoconfiguration itself initialised the library
     * via {@link #libraryName}.
     */
    private boolean shutdownOnClose = false;

    /** How long {@link #shutdownOnClose} waits for in-flight native tasks. */
    private Duration shutdownTimeout = Duration.ofSeconds(10);

    /** Request-id handling of the proxy controller. */
    private final RequestId requestId = new RequestId();

    /** Thread pool of the WebFlux proxy's streamed responses. */
    private final ReactiveStreaming reactiveStreaming = new ReactiveStreaming();

    /**
     * WebFlux on reactor-netty only: whether the event loop runs the Rust handler of a buffered request
     * itself up to its first wait, and answers one that never waits without a thread change. Default
     * {@code false}: every handler runs on a Tokio worker. Leave it off when a handler computes for long or
     * blocks before its first {@code .await}: it holds up every connection of that event loop meanwhile.
     */
    private boolean reactivePollFirst = false;

    /**
     * springdoc-openapi integration ({@code vespera.bridge.springdoc.*}):
     * shows the Rust app's OpenAPI document in the application's Swagger UI.
     * Only active when springdoc is on the classpath.
     */
    @NestedConfigurationProperty
    private final VesperaSpringdocProperties springdoc = new VesperaSpringdocProperties();

    /** WebSocket routes of the Rust app ({@code vespera.bridge.websocket.*}). */
    @NestedConfigurationProperty
    private final VesperaWebSocketProperties websocket = new VesperaWebSocketProperties();

    /**
     * Path patterns (Spring {@code PathPattern} syntax, matched against the
     * path within the application) the proxy controller serves.  Default
     * {@code /**}: every path no more specific Spring MVC handler claims.
     * Paths outside the list are not mapped to the proxy and fall through to
     * the rest of Spring MVC (other handler mappings, static resources, then
     * {@code 404}).  Also limits which CORS preflights {@code cors=rust}
     * routes to Rust.
     */
    private List<String> includePatterns = new ArrayList<>(ProxyPathDefaults.INCLUDE);

    /**
     * Path patterns (Spring {@code PathPattern} syntax) the proxy controller
     * never serves, even when they match {@link #includePatterns} (e.g.
     * {@code /static/**}).  Excluded requests fall through to the rest of
     * Spring MVC (other handler mappings, static resources, then
     * {@code 404}).  Default: none.
     */
    private List<String> excludePatterns = new ArrayList<>();

    public String getAppHeader() {
        return appHeader;
    }

    public void setAppHeader(String appHeader) {
        this.appHeader = appHeader;
    }

    /** The allowlist, or {@code null} when {@code vespera.bridge.exposed-apps} is absent. */
    public List<String> getExposedApps() {
        return exposedApps;
    }

    public void setExposedApps(List<String> exposedApps) {
        this.exposedApps = exposedApps == null ? null : new ArrayList<>(exposedApps);
    }

    public boolean isControllerEnabled() {
        return controllerEnabled;
    }

    public void setControllerEnabled(boolean controllerEnabled) {
        this.controllerEnabled = controllerEnabled;
    }

    public CorsHandling getCors() {
        return cors;
    }

    public void setCors(CorsHandling cors) {
        this.cors = cors == null ? CorsHandling.RUST : cors;
    }

    public String getDispatchMode() {
        return dispatchMode;
    }

    public void setDispatchMode(String dispatchMode) {
        this.dispatchMode = dispatchMode;
    }

    public boolean isDirectRetryOnOverflow() {
        return directRetryOnOverflow;
    }

    public void setDirectRetryOnOverflow(boolean directRetryOnOverflow) {
        this.directRetryOnOverflow = directRetryOnOverflow;
    }

    public boolean isForwardPrincipal() {
        return forwardPrincipal;
    }

    public void setForwardPrincipal(boolean forwardPrincipal) {
        this.forwardPrincipal = forwardPrincipal;
    }

    public boolean isMultipartPassthrough() {
        return multipartPassthrough;
    }

    public void setMultipartPassthrough(boolean multipartPassthrough) {
        this.multipartPassthrough = multipartPassthrough;
    }

    public boolean isFastHandlerAdapter() {
        return fastHandlerAdapter;
    }

    public void setFastHandlerAdapter(boolean fastHandlerAdapter) {
        this.fastHandlerAdapter = fastHandlerAdapter;
    }

    public Boolean getContainerCompression() {
        return containerCompression;
    }

    public void setContainerCompression(Boolean containerCompression) {
        this.containerCompression = containerCompression;
    }

    public long getMaxBufferedRequestBytes() {
        return maxBufferedRequestBytes;
    }

    /**
     * @throws IllegalArgumentException for a negative size (rejected at
     *         binding: the proxy would otherwise read it as {@code 0} = unlimited)
     */
    public void setMaxBufferedRequestBytes(long maxBufferedRequestBytes) {
        Native.requireNonNegativeProperty("vespera.bridge.max-buffered-request-bytes",
                maxBufferedRequestBytes);
        this.maxBufferedRequestBytes = maxBufferedRequestBytes;
    }

    public long getMaxBufferedResponseBytes() {
        return maxBufferedResponseBytes;
    }

    /**
     * @throws IllegalArgumentException for a negative size (rejected at
     *         binding: the proxy would otherwise read it as {@code 0} = unlimited)
     */
    public void setMaxBufferedResponseBytes(long maxBufferedResponseBytes) {
        Native.requireNonNegativeProperty("vespera.bridge.max-buffered-response-bytes",
                maxBufferedResponseBytes);
        this.maxBufferedResponseBytes = maxBufferedResponseBytes;
    }

    public int getAsyncPoolSize() {
        return asyncPoolSize;
    }

    public void setAsyncPoolSize(int asyncPoolSize) {
        this.asyncPoolSize = asyncPoolSize;
    }

    public boolean isClearThreadlocalsAfterRequest() {
        return clearThreadlocalsAfterRequest;
    }

    public void setClearThreadlocalsAfterRequest(boolean clearThreadlocalsAfterRequest) {
        this.clearThreadlocalsAfterRequest = clearThreadlocalsAfterRequest;
    }

    public Native getNative() {
        return nativeSettings;
    }

    public String getLibraryName() {
        return libraryName;
    }

    public void setLibraryName(String libraryName) {
        this.libraryName = libraryName;
    }

    public boolean isShutdownOnClose() {
        return shutdownOnClose;
    }

    public void setShutdownOnClose(boolean shutdownOnClose) {
        this.shutdownOnClose = shutdownOnClose;
    }

    public Duration getShutdownTimeout() {
        return shutdownTimeout;
    }

    public void setShutdownTimeout(Duration shutdownTimeout) {
        this.shutdownTimeout = shutdownTimeout == null ? Duration.ZERO : shutdownTimeout;
    }

    public RequestId getRequestId() {
        return requestId;
    }

    public ReactiveStreaming getReactiveStreaming() {
        return reactiveStreaming;
    }

    public boolean isReactivePollFirst() {
        return reactivePollFirst;
    }

    public void setReactivePollFirst(boolean reactivePollFirst) {
        this.reactivePollFirst = reactivePollFirst;
    }

    public VesperaSpringdocProperties getSpringdoc() {
        return springdoc;
    }

    public VesperaWebSocketProperties getWebsocket() {
        return websocket;
    }

    public List<String> getIncludePatterns() {
        return includePatterns;
    }

    /**
     * {@code null} keeps the whole-URL-space default; a non-null list must name at least one
     * pattern (checked at startup by {@link #proxyPathPatterns()}).
     */
    public void setIncludePatterns(List<String> includePatterns) {
        this.includePatterns = includePatterns == null ? null : new ArrayList<>(includePatterns);
    }

    public List<String> getExcludePatterns() {
        return excludePatterns;
    }

    public void setExcludePatterns(List<String> excludePatterns) {
        this.excludePatterns = excludePatterns == null ? new ArrayList<>() : new ArrayList<>(excludePatterns);
    }

    /**
     * {@link #includePatterns} / {@link #excludePatterns}, validated (an unset
     * include list means {@code /**}; a set one with no non-blank entry fails).
     *
     * @throws IllegalArgumentException for an invalid pattern, or an include list naming none
     */
    ProxyPathPatterns proxyPathPatterns() {
        return new ProxyPathPatterns(includePatterns, excludePatterns);
    }

    /** As {@link #proxyPathPatterns()}, plus {@code implicitExcludes} (e.g. {@link SpringdocUiPaths}). */
    ProxyPathPatterns proxyPathPatterns(java.util.Collection<String> implicitExcludes) {
        if (implicitExcludes.isEmpty()) {
            return proxyPathPatterns();
        }
        java.util.List<String> exclude = new java.util.ArrayList<>();
        if (excludePatterns != null) {
            exclude.addAll(excludePatterns);
        }
        exclude.addAll(implicitExcludes);
        return new ProxyPathPatterns(includePatterns, exclude);
    }

    /**
     * {@code vespera.bridge.request-id.*}: when enabled, the proxy uses the
     * client's request id (a 1–128 character visible-ASCII token) or
     * generates a UUID, forwards it to Rust under {@link #header}, echoes it
     * on the response unless Rust set that header, and exposes it as the
     * SLF4J MDC key {@code requestId} while dispatching.
     */
    public static class RequestId {
        /**
         * Whether the proxy reads (or generates), forwards, echoes and
         * MDC-logs a request id.  Default {@code true}.
         */
        private boolean enabled = true;

        /**
         * Request-id header: read from the client, forwarded to Rust and
         * echoed on the response.  Default {@code X-Request-Id}.
         */
        private String header = "X-Request-Id";

        public boolean isEnabled() {
            return enabled;
        }

        public void setEnabled(boolean enabled) {
            this.enabled = enabled;
        }

        public String getHeader() {
            return header;
        }

        public void setHeader(String header) {
            this.header = header;
        }

        /** The header the controller uses, or {@code null} when disabled. */
        String effectiveHeader() {
            return enabled && header != null && !header.isBlank() ? header.trim() : null;
        }
    }

    /**
     * {@code vespera.bridge.reactive-streaming.*}: the dedicated, bounded
     * {@link VesperaStreamingExecutor} the WebFlux proxy runs streamed
     * responses ({@code text/event-stream} / NDJSON) on — each holds one
     * thread for its lifetime, so they never touch Reactor's shared
     * {@code boundedElastic}.  Once {@link #maxThreads} streams run and
     * {@link #maxQueued} more wait, further requests that explicitly ask for
     * a stream (an {@code Accept} naming {@code text/event-stream} / NDJSON)
     * get {@code 503}; a bodyless GET whose {@code Accept} only may match a
     * stream (a wildcard media range such as {@code text/*} or the any-type
     * range) falls back to the buffered path
     * instead (see {@link VesperaReactiveProxyHandler}).  Servlet applications
     * ignore it.
     */
    public static class ReactiveStreaming {
        /**
         * Streamed responses that run concurrently (one thread each).
         * Default {@code 0} = 10 × available processors (the cap of Reactor's
         * {@code boundedElastic}).
         */
        private int maxThreads = 0;

        /**
         * Streamed responses that wait (FIFO) for a free thread once
         * {@code max-threads} run; beyond that the proxy answers {@code 503}.
         * Default {@code 100}; {@code 0} rejects as soon as every thread is
         * busy.
         */
        private int maxQueued = 100; // VesperaStreamingExecutor.DEFAULT_MAX_QUEUED (a literal for the metadata)

        public int getMaxThreads() {
            return maxThreads;
        }

        /**
         * @throws IllegalArgumentException for a negative count (the executor
         *         would otherwise read it as the default without saying so)
         */
        public void setMaxThreads(int maxThreads) {
            Native.requireNonNegativeProperty("vespera.bridge.reactive-streaming.max-threads",
                    maxThreads);
            this.maxThreads = maxThreads;
        }

        public int getMaxQueued() {
            return maxQueued;
        }

        /**
         * @throws IllegalArgumentException for a negative count (the executor
         *         would otherwise read it as {@code 0} without saying so)
         */
        public void setMaxQueued(int maxQueued) {
            Native.requireNonNegativeProperty("vespera.bridge.reactive-streaming.max-queued",
                    maxQueued);
            this.maxQueued = maxQueued;
        }
    }

    /**
     * Rust-side knobs under {@code vespera.bridge.native.*}.  Every field is
     * nullable: {@code null} means "not configured here".  They only take
     * effect before the first native dispatch; a late value is logged and
     * ignored by {@link VesperaBridge}.  A negative value is rejected with an
     * {@link IllegalArgumentException} when it is bound (see
     * {@link #requireNonNegative}); so is {@code 0} for the runtime pair
     * ({@link #requirePositive}), while {@code 0} keeps its documented meaning
     * for the others.
     */
    public static class Native {

        /** Shared Tokio runtime worker threads (1–1024). */
        private Integer workerThreads;

        /** Shared Tokio runtime blocking-pool cap (1–8192, native default 512). */
        private Integer maxBlockingThreads;

        /** Buffered request-body cap in bytes ({@code 0} = unlimited, native default 64 MiB). */
        private Long maxRequestBytes;

        /** Streamed request-body cap in bytes ({@code 0} = unlimited, the native default). */
        private Long maxStreamingRequestBytes;

        /**
         * Buffered response-body cap in bytes ({@code 0} = unlimited for the
         * native cap only). {@code 0} here lifts the Rust-side cap and nothing
         * else: the Spring proxy's own SYNC/ASYNC check still uses
         * {@code vespera.bridge.max-buffered-response-bytes} (default 64 MiB),
         * so that property must also be {@code 0} for unlimited buffered
         * responses. When this property is unset and
         * {@code -Dvespera.limits.maxBufferedResponseBytes}
         * and {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} are both unset, Spring
         * forwards {@code vespera.bridge.max-buffered-response-bytes} (64 MiB)
         * instead, so the native 256 MiB default applies only outside Spring.
         */
        private Long maxBufferedResponseBytes;

        /** Per-dispatch deadline ({@code 0} = disabled, the native default). */
        private Duration dispatchTimeout;

        /** {@code dispatchAsync} in-flight cap ({@code 0} = unlimited, native default 4096). */
        private Integer asyncMaxInFlight;

        /**
         * Concurrent bidirectional-streaming upload producers on the blocking
         * pool ({@code 0} = unlimited, native default 256); further uploads
         * wait for a slot.
         */
        private Integer maxRequestProducers;

        /**
         * Inline request-body reads of a bidirectional-streaming dispatch before
         * the producer takes over (native default 3; {@code 0} = off; clamped to
         * 4096). Above the default it applies to bodies that declare their
         * {@code Content-Length}. An inline read blocks the calling thread, so a
         * handler's own timer around a body read cannot fire while the host source
         * blocks: raise it only when handlers do not time their own body reads.
         * Outside Spring the system property {@code vespera.streaming.inlinePulls}
         * and {@code VESPERA_STREAMING_INLINE_PULLS} apply.
         */
        private Integer streamingInlinePulls;

        /**
         * Whether Rust gives a non-empty request body without a Content-Type the
         * header {@code content-type: application/json} (native default
         * {@code true}). Set {@code false} for browser-facing apps: a browser can
         * send an untyped body cross-site without a CORS preflight, and the
         * default makes axum's {@code Json<T>} accept it ({@code false}: 415).
         */
        private Boolean defaultJsonContentType;

        /**
         * DIRECT overflow stash: most finished responses kept for a later fetch
         * at once (native default 4096; 1 - 1048576). Past it a fresh overflow
         * is answered {@code 500} with {@code handler_ran=true} metadata.
         */
        private Integer directStashMaxEntries;

        /**
         * DIRECT overflow stash: most bytes the kept responses hold together
         * (at least 1; native default 4 x the native buffered-response cap,
         * 1 GiB when that cap is unlimited).
         */
        private Long directStashMaxBytes;

        /** DIRECT overflow stash: how long an unredeemed response is kept (100 ms - 10 min, default 30 s). */
        private Duration directStashTtl;

        public Integer getDirectStashMaxEntries() {
            return directStashMaxEntries;
        }

        public void setDirectStashMaxEntries(Integer directStashMaxEntries) {
            requirePositive("direct-stash-max-entries", directStashMaxEntries);
            this.directStashMaxEntries = directStashMaxEntries;
        }

        public Long getDirectStashMaxBytes() {
            return directStashMaxBytes;
        }

        public void setDirectStashMaxBytes(Long directStashMaxBytes) {
            requirePositive("direct-stash-max-bytes", directStashMaxBytes);
            this.directStashMaxBytes = directStashMaxBytes;
        }

        public Duration getDirectStashTtl() {
            return directStashTtl;
        }

        /**
         * @throws IllegalArgumentException for a zero or negative duration
         */
        public void setDirectStashTtl(Duration directStashTtl) {
            if (directStashTtl != null && (directStashTtl.isNegative() || directStashTtl.isZero())) {
                throw new IllegalArgumentException(
                        "vespera.bridge.native.direct-stash-ttl must be positive: " + directStashTtl);
            }
            this.directStashTtl = directStashTtl;
        }

        public Boolean getDefaultJsonContentType() {
            return defaultJsonContentType;
        }

        public void setDefaultJsonContentType(Boolean defaultJsonContentType) {
            this.defaultJsonContentType = defaultJsonContentType;
        }

        public Integer getMaxRequestProducers() {
            return maxRequestProducers;
        }

        public void setMaxRequestProducers(Integer maxRequestProducers) {
            requireNonNegative("max-request-producers", maxRequestProducers);
            this.maxRequestProducers = maxRequestProducers;
        }

        public Integer getStreamingInlinePulls() {
            return streamingInlinePulls;
        }

        public void setStreamingInlinePulls(Integer streamingInlinePulls) {
            requireNonNegative("streaming-inline-pulls", streamingInlinePulls);
            this.streamingInlinePulls = streamingInlinePulls;
        }

        public Integer getWorkerThreads() {
            return workerThreads;
        }

        public void setWorkerThreads(Integer workerThreads) {
            requirePositive("worker-threads", workerThreads);
            this.workerThreads = workerThreads;
        }

        public Integer getMaxBlockingThreads() {
            return maxBlockingThreads;
        }

        public void setMaxBlockingThreads(Integer maxBlockingThreads) {
            requirePositive("max-blocking-threads", maxBlockingThreads);
            this.maxBlockingThreads = maxBlockingThreads;
        }

        public Long getMaxRequestBytes() {
            return maxRequestBytes;
        }

        public void setMaxRequestBytes(Long maxRequestBytes) {
            requireNonNegative("max-request-bytes", maxRequestBytes);
            this.maxRequestBytes = maxRequestBytes;
        }

        public Long getMaxStreamingRequestBytes() {
            return maxStreamingRequestBytes;
        }

        public void setMaxStreamingRequestBytes(Long maxStreamingRequestBytes) {
            requireNonNegative("max-streaming-request-bytes", maxStreamingRequestBytes);
            this.maxStreamingRequestBytes = maxStreamingRequestBytes;
        }

        public Long getMaxBufferedResponseBytes() {
            return maxBufferedResponseBytes;
        }

        public void setMaxBufferedResponseBytes(Long maxBufferedResponseBytes) {
            requireNonNegative("max-buffered-response-bytes", maxBufferedResponseBytes);
            this.maxBufferedResponseBytes = maxBufferedResponseBytes;
        }

        public Duration getDispatchTimeout() {
            return dispatchTimeout;
        }

        /**
         * @throws IllegalArgumentException for a negative duration (rejected
         *         at startup instead of being silently ignored)
         */
        public void setDispatchTimeout(Duration dispatchTimeout) {
            if (dispatchTimeout != null && dispatchTimeout.isNegative()) {
                throw new IllegalArgumentException("vespera.bridge.native.dispatch-timeout must not be"
                        + " negative (0 = disabled): " + dispatchTimeout);
            }
            this.dispatchTimeout = dispatchTimeout;
        }

        /**
         * The native deadline in milliseconds: {@code 0} only for a zero
         * duration (disabled); any positive duration rounds up to at least
         * {@code 1} ms instead of truncating to "disabled".
         */
        static long dispatchTimeoutMillis(Duration timeout) {
            if (timeout.isZero()) {
                return 0;
            }
            long millis;
            try {
                millis = timeout.toMillis();
            } catch (ArithmeticException huge) {
                return Long.MAX_VALUE;
            }
            if (millis == Long.MAX_VALUE || Duration.ofMillis(millis).equals(timeout)) {
                return millis;
            }
            return millis + 1;
        }

        public Integer getAsyncMaxInFlight() {
            return asyncMaxInFlight;
        }

        public void setAsyncMaxInFlight(Integer asyncMaxInFlight) {
            requireNonNegative("async-max-in-flight", asyncMaxInFlight);
            this.asyncMaxInFlight = asyncMaxInFlight;
        }

        /**
         * Rejects a negative value when it is bound. A negative number is the
         * "leave untouched" sentinel of the {@link VesperaBridge} setters, so
         * accepting it here would silently keep the native default (for
         * {@code async-max-in-flight: -1}, the 4096 cap instead of the
         * "unlimited" the operator meant).
         *
         * @throws IllegalArgumentException for a negative value
         */
        static void requireNonNegative(String key, Number value) {
            requireNonNegativeProperty("vespera.bridge.native." + key, value);
        }

        /** {@link #requireNonNegative} for a full property name (outside {@code native.*}). */
        static void requireNonNegativeProperty(String property, Number value) {
            if (value != null && value.longValue() < 0) {
                throw new IllegalArgumentException(property + " must not be negative: " + value);
            }
        }

        /**
         * Rejects a value below {@code 1} when it is bound: for the runtime
         * pair {@code 0} would otherwise be the "leave untouched" sentinel of
         * {@link VesperaBridge#configureRuntime}, silently keeping the native default.
         *
         * @throws IllegalArgumentException for a value below 1
         */
        static void requirePositive(String key, Number value) {
            if (value != null && value.longValue() < 1) {
                throw new IllegalArgumentException("vespera.bridge.native." + key
                        + " must be at least 1 (unset keeps the native default): " + value);
            }
        }

        /**
         * Forward every configured value to {@link VesperaBridge}.  Unset
         * values are passed as that method's "leave untouched" sentinel
         * ({@code 0} for the runtime pair, {@code -1} otherwise).
         */
        void apply() {
            apply(-1);
        }

        /**
         * As {@link #apply()}, also aligning the native buffered-response cap
         * with the bridge's {@code bridgeResponseCap}
         * ({@code vespera.bridge.max-buffered-response-bytes}, {@code < 0} =
         * don't) when no native value was configured explicitly (this
         * property, {@code -Dvespera.limits.maxBufferedResponseBytes},
         * {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} or a programmatic
         * {@code configureLimits}, before or after {@code init}, including a
         * value an earlier context already forwarded): Rust then stops collecting an oversized
         * SYNC / ASYNC response before it is allocated on either heap. An
         * environment value the Rust side ignores (blank, {@code 64MiB},
         * {@code -1}) counts as absent.
         */
        void apply(long bridgeResponseCap) {
            apply(bridgeResponseCap, System::getenv);
        }

        /** {@link #apply(long)} with the environment read through {@code env} (tests). */
        void apply(long bridgeResponseCap, UnaryOperator<String> env) {
            if (maxBufferedResponseBytes == null && bridgeResponseCap >= 0
                    && !VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES.explicitlyConfigured()
                    && VesperaNativeConfig.responseCapVariable(env) < 0) {
                VesperaBridge.configureLimits(-1, -1, bridgeResponseCap);
            }
            if (workerThreads != null || maxBlockingThreads != null) {
                VesperaBridge.configureRuntime(
                        workerThreads == null ? 0 : workerThreads,
                        maxBlockingThreads == null ? 0 : maxBlockingThreads);
            }
            if (maxRequestBytes != null || maxStreamingRequestBytes != null
                    || maxBufferedResponseBytes != null) {
                VesperaBridge.configureLimits(
                        maxRequestBytes == null ? -1 : maxRequestBytes,
                        maxStreamingRequestBytes == null ? -1 : maxStreamingRequestBytes,
                        maxBufferedResponseBytes == null ? -1 : maxBufferedResponseBytes);
            }
            if (dispatchTimeout != null) {
                VesperaBridge.configureDispatchTimeout(dispatchTimeoutMillis(dispatchTimeout));
            }
            if (asyncMaxInFlight != null) {
                VesperaBridge.configureAsyncMaxInFlight(asyncMaxInFlight);
            }
            if (maxRequestProducers != null) {
                VesperaBridge.configureMaxRequestProducers(maxRequestProducers);
            }
            if (streamingInlinePulls != null) {
                VesperaBridge.configureStreamingInlinePulls(streamingInlinePulls);
            }
            if (defaultJsonContentType != null) {
                VesperaBridge.configureDefaultJsonContentType(defaultJsonContentType);
            }
            if (directStashMaxEntries != null || directStashMaxBytes != null || directStashTtl != null) {
                VesperaNativeConfig.configureDirectStash(
                        directStashMaxEntries == null ? -1 : directStashMaxEntries,
                        directStashMaxBytes == null ? -1 : directStashMaxBytes,
                        directStashTtl == null ? -1 : dispatchTimeoutMillis(directStashTtl));
            }
        }
    }
}
