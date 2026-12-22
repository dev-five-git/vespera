package com.devfive.vespera.bridge;

import org.springframework.boot.autoconfigure.AutoConfiguration;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnNotWarDeployment;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWarDeployment;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWebApplication;
import org.springframework.boot.context.properties.EnableConfigurationProperties;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.ImportRuntimeHints;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.beans.factory.annotation.Qualifier;

import jakarta.servlet.Filter;
import jakarta.servlet.FilterChain;
import jakarta.servlet.ServletRequest;
import jakarta.servlet.ServletResponse;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Spring Boot autoconfigure entry point for vespera-bridge.
 *
 * <p>Wires up zero-configuration defaults so a typical Spring Boot
 * app needs only {@link VesperaBridge#init(String)} and the
 * routes published in vespera's {@code openapi.json} are reachable
 * at the same URLs.  Most beans are gated by
 * {@code @ConditionalOnMissingBean}, so any user-supplied custom
 * bean automatically wins.  Exceptions: the thread-local cleanup filter
 * and the multipart resolver installer are gated by a property only, and
 * the startup check is unconditional (a user bean of its type is added
 * alongside it).
 *
 * <p>Customization recipes:
 * <ul>
 *   <li><strong>Header name</strong>:
 *       set {@code vespera.bridge.app-header}.</li>
 *   <li><strong>Exposed apps (security)</strong>:
 *       set {@code vespera.bridge.exposed-apps} — the app header is
 *       client-controlled, so restrict which apps it may select.</li>
 *   <li><strong>Custom app selection</strong>:
 *       register a {@code @Bean AppNameResolver} —
 *       the default {@link HeaderAppNameResolver} is automatically
 *       disabled.</li>
 *   <li><strong>Conservative dispatch mode (opt-out from smart)</strong>:
 *       set {@code vespera.bridge.dispatch-mode=bidirectional-streaming}
 *       to restore the pre-0.2.0 default
 *       ({@link BidirectionalStreamingDispatchModeResolver}) — every
 *       request that may carry a body streams both ways. Use when
 *       you want maximally uniform handler invocation semantics and
 *       are willing to pay the ~24 µs/request streaming cost on
 *       small JSON-RPC payloads.</li>
 *   <li><strong>Custom dispatch mode policy</strong>:
 *       register a {@code @Bean DispatchModeResolver} —
 *       the default {@link SmartDispatchModeResolver} is
 *       automatically disabled.</li>
 *   <li><strong>Forwarded principal</strong>:
 *       the authenticated servlet / Spring Security principal is
 *       forwarded to Rust ({@code vespera::inprocess::Principal}); set
 *       {@code vespera.bridge.forward-principal=false} to stop it, or
 *       register a {@code @Bean PrincipalResolver} to customise it.</li>
 *   <li><strong>Proxied URL space</strong>:
 *       set {@code vespera.bridge.include-patterns} /
 *       {@code vespera.bridge.exclude-patterns} — excluded paths fall
 *       through to other controllers and static resources.</li>
 *   <li><strong>Programmatic calls</strong>: inject the
 *       {@link VesperaClient} bean (replaceable) to call the Rust app
 *       from services, jobs or listeners without HTTP.</li>
 *   <li><strong>Completely BYO controller</strong>:
 *       set {@code vespera.bridge.controller-enabled=false} and
 *       provide your own {@code @RestController} that calls the
 *       {@link VesperaBridge} native methods directly.</li>
   *   <li><strong>Async response continuation executor</strong>:
   *       replace the {@code vesperaBridgeAsyncResponseExecutor} bean
   *       ({@link VesperaAsyncResponseExecutor#of}). The default is a small
   *       named daemon-thread pool, wrapped so that it is not an
   *       {@code Executor} bean (Boot's {@code applicationTaskExecutor} stays).</li>
 * </ul>
 *
 * <p><strong>0.2.0 behavior change:</strong> the autoconfigured
 * default {@link DispatchModeResolver} flipped from
 * {@link BidirectionalStreamingDispatchModeResolver} to
 * {@link SmartDispatchModeResolver}. Measured on a small {@code GET
 * /health} round-trip through the real JNI boundary: DIRECT 2.2 µs /
 * SYNC 3.2 µs vs the old bidirectional 24.1 µs. Restore the old
 * behavior with {@code vespera.bridge.dispatch-mode=bidirectional-streaming}.
 */
// Class-name (not Class-literal) guard: evaluated from bytecode metadata, so this
// configuration is skipped cleanly when Spring MVC or the servlet API is absent
// (Spring is a provided dependency since the bridge stopped exporting the
// starter), instead of failing on a missing class.
@AutoConfiguration(after = VesperaBridgeCoreAutoConfiguration.class)
@ConditionalOnClass(name = {
        "jakarta.servlet.Servlet",
        "org.springframework.web.servlet.DispatcherServlet"})
@ConditionalOnWebApplication(type = ConditionalOnWebApplication.Type.SERVLET)
@EnableConfigurationProperties(VesperaBridgeProperties.class)
@ImportRuntimeHints({VesperaBridgeRuntimeHints.class, VesperaSecurityRuntimeHints.class})
public class VesperaBridgeAutoConfiguration {

    /**
     * {@code vespera.bridge.library-name}: initialise the native library
     * unless the application already did. Returns whether this call loaded it.
     */
    static boolean autoInit(String libraryName) {
        return VesperaBridgeNativeSettings.autoInit(libraryName);
    }

    @Bean
    @ConditionalOnMissingBean
    public AppNameResolver vesperaBridgeAppNameResolver(VesperaBridgeProperties props) {
        return new HeaderAppNameResolver(props.getAppHeader(), props.getExposedApps());
    }

    /**
     * Trusted principal forwarded to Rust: the authenticated servlet principal
     * ({@link ServletPrincipalResolver}) unless
     * {@code vespera.bridge.forward-principal=false}, which forwards none.
     */
    @Bean
    @ConditionalOnMissingBean
    public PrincipalResolver vesperaBridgePrincipalResolver(VesperaBridgeProperties props) {
        return props.isForwardPrincipal() ? new ServletPrincipalResolver() : PrincipalResolver.none();
    }

    /**
     * Opt-out conservative dispatch mode: every request that may
     * carry a body streams both ways
     * ({@link BidirectionalStreamingDispatchModeResolver}). Restores
     * the pre-0.2.0 default.
     *
     * <p>Declared <em>before</em> the autoconfigured default so that
     * {@code @ConditionalOnMissingBean} on the default skips when this
     * one is created.  Opt-in via
     * {@code vespera.bridge.dispatch-mode=bidirectional-streaming};
     * the autoconfigured default is now
     * {@link SmartDispatchModeResolver} because DIRECT/SYNC are
     * 7–11× cheaper than streaming for small bounded requests
     * (measured 2.2–3.2 µs vs 24.1 µs on a small {@code GET /health}).
     */
    @Bean
    @ConditionalOnProperty(
            prefix = "vespera.bridge",
            name = "dispatch-mode",
            havingValue = "bidirectional-streaming")
    @ConditionalOnMissingBean
    public DispatchModeResolver vesperaBridgeBidirectionalStreamingDispatchModeResolver() {
        return new BidirectionalStreamingDispatchModeResolver();
    }

    /**
     * Autoconfigured default since 0.2.0:
     * {@link SmartDispatchModeResolver} picks per request — DIRECT
     * (pooled direct buffers, no JNI array copies) for small/bodyless
     * safe requests and (since 0.9.2) small unsafe requests (SYNC for the
     * latter on a virtual thread), BIDIRECTIONAL_STREAMING for everything else.
     *
     * <p>The two trade-offs callers accept on the new default:
     * <ul>
     *   <li>A DIRECT response that overflows the pooled buffer is kept on
     *       the Rust side and fetched into a grown buffer, or streamed
     *       from there beyond {@code vespera.direct.maxBufferBytes}
     *       (default 4 MiB): the handler runs once. Only the rare
     *       stash-less fallback re-runs it, which is why DIRECT stays
     *       restricted to safe methods (GET/HEAD/OPTIONS).</li>
     *   <li>SYNC buffers the full response on the JVM heap. The
     *       256 KiB request-size gate keeps the response size
     *       reasonable for JSON-RPC-shaped traffic.</li>
     * </ul>
     *
     * <p>Restore the pre-0.2.0 behavior with
     * {@code vespera.bridge.dispatch-mode=bidirectional-streaming}.
     */
    @Bean
    @ConditionalOnMissingBean
    public DispatchModeResolver vesperaBridgeDispatchModeResolver(VesperaBridgeProperties props) {
        // This default bean is created for `dispatch-mode=smart` AND for any
        // unrecognized value (the `bidirectional-streaming` opt-out has its own
        // @ConditionalOnProperty bean above). Surface a typo instead of letting
        // it silently change dispatch semantics to smart.
        String mode = props.getDispatchMode();
        if (mode != null
                && !mode.equalsIgnoreCase("smart")
                && !mode.equalsIgnoreCase("bidirectional-streaming")) {
            throw new IllegalArgumentException(
                    "Unrecognized vespera.bridge.dispatch-mode '" + mode
                            + "'. Valid values: 'smart' (default), 'bidirectional-streaming'.");
        }
        return new SmartDispatchModeResolver();
    }

    @Bean("vesperaBridgeAsyncResponseExecutor")
    @ConditionalOnMissingBean(name = "vesperaBridgeAsyncResponseExecutor")
    public VesperaAsyncResponseExecutor vesperaBridgeAsyncResponseExecutor(VesperaBridgeProperties props) {
        // Wrapped in a non-Executor holder: an Executor-typed bean would make
        // Boot's TaskExecutionAutoConfiguration (@ConditionalOnMissingBean(Executor))
        // skip the application's `applicationTaskExecutor`.
        // Default (asyncPoolSize <= 0) preserves the historical sizing:
        // Math.max(2, Math.min(4, cpus)). A positive vespera.bridge.async-pool-size
        // overrides the cap for high-concurrency async dispatch (clamped to >= 1).
        int configured = props.getAsyncPoolSize();
        int threads = configured > 0
                ? configured
                : Math.max(2, Math.min(4, Runtime.getRuntime().availableProcessors()));
        AtomicInteger seq = new AtomicInteger(1);
        ThreadFactory factory = task -> {
            Thread thread = new Thread(task, "vespera-bridge-async-response-" + seq.getAndIncrement());
            thread.setDaemon(true);
            return thread;
        };
        int queueCapacity = Math.max(256, threads * 256);
        return VesperaAsyncResponseExecutor.of(new ThreadPoolExecutor(
                threads,
                threads,
                0L,
                TimeUnit.MILLISECONDS,
                new LinkedBlockingQueue<>(queueCapacity),
                factory,
                // AbortPolicy, NOT CallerRunsPolicy: this executor's tasks are
                // submitted from the thread that completes the native dispatch
                // future — a Rust Tokio worker. CallerRunsPolicy would run the
                // heavy wire-response build on that Tokio worker under
                // saturation, stealing native dispatch capacity (violating the
                // documented "no heavy continuations on Tokio workers"
                // contract). AbortPolicy rejects instead. The proxy admits an
                // ASYNC request against this pool's capacity (max threads +
                // queue, AsyncAdmission) BEFORE the Rust handler runs, so a
                // saturated pool answers 503 without executing the request;
                // an admitted completion is not answered 503 for capacity: the
                // permit is released inside the pool task, so a completion can
                // still hit a full pool in that instant and is then built on
                // the completing thread (AsyncProxyResponses.buildOn). That
                // fallback is the one accepted exception to "no heavy work on
                // Tokio workers": it runs only for a completion the pool refused
                // after admission, and it is the cheap wire-header decode with a
                // zero-copy body view (the body bytes are not copied), never the
                // handler or a body copy.
                new ThreadPoolExecutor.AbortPolicy()));
    }

    /**
     * WAR deployment: the container's worker threads outlive this context
     * (redeploys), so every request destroyed after the close starts clears
     * its thread's buffers ({@code ServletRequestListener}).
     */
    @Bean
    @ConditionalOnWarDeployment
    @ConditionalOnMissingBean
    public VesperaBridgeThreadLocalCleanup vesperaBridgeThreadLocalCleanup() {
        return new VesperaBridgeThreadLocalCleanup();
    }

    /**
     * Embedded server: its worker threads stop with this context, so no
     * request listener (which would make Tomcat build listener events for
     * every request and request attribute of the application); the close
     * clears the closing thread and, through the proxy, the threads that
     * finish a proxied request while the server drains.
     */
    @Bean
    @ConditionalOnNotWarDeployment
    @ConditionalOnMissingBean(VesperaBridgeThreadLocalCleanup.class)
    static VesperaBridgeContextCloseCleanup vesperaBridgeContextCloseCleanup(
            ObjectProvider<VesperaProxyController> proxies) {
        return new VesperaBridgeContextCloseCleanup(proxies);
    }

    @Bean
    @ConditionalOnProperty(
            prefix = "vespera.bridge",
            name = "clear-threadlocals-after-request",
            havingValue = "true")
    public FilterRegistrationBean<Filter> vesperaBridgeThreadLocalCleanupFilter() {
        FilterRegistrationBean<Filter> registration = new FilterRegistrationBean<>();
        registration.setFilter((ServletRequest request, ServletResponse response, FilterChain chain) -> {
            try {
                chain.doFilter(request, response);
            } finally {
                VesperaBridge.clearCurrentThreadBuffers();
            }
        });
        registration.setName("vesperaBridgeThreadLocalCleanupFilter");
        registration.setOrder(Integer.MAX_VALUE);
        return registration;
    }

    @Bean
    @ConditionalOnProperty(
        prefix = "vespera.bridge",
        name = "controller-enabled",
        havingValue = "true",
        matchIfMissing = true)
    @ConditionalOnMissingBean
    public VesperaProxyController vesperaProxyController(
            AppNameResolver appResolver,
            DispatchModeResolver modeResolver,
            @Qualifier("vesperaBridgeAsyncResponseExecutor") Object asyncResponseExecutor,
            VesperaBridgeProperties props,
            VesperaBridgeNativeSettings nativeSettings,
            ObjectProvider<DispatchObserver> observers,
            PrincipalResolver principalResolver,
            org.springframework.core.env.Environment env) {
        // Fail at startup on a bad vespera.direct.oversize-policy, not on the
        // first oversized request.
        VesperaDirectBufferPool.validateOversizePolicy();
        VesperaProxyController controller = new VesperaProxyController(
                appResolver,
                modeResolver,
                VesperaAsyncResponseExecutor.unwrap(asyncResponseExecutor),
                props.isDirectRetryOnOverflow(),
                props.getMaxBufferedRequestBytes(),
                props.getMaxBufferedResponseBytes(),
                props.getRequestId().effectiveHeader(),
                observers.orderedStream().toList(),
                props.getCors(),
                principalResolver);
        // A compressing container copies every direct chunk of a large body
        // into a fresh array (see ServletByteBufferWrite): such bodies then
        // take the allocation-free scratch copy instead.
        Boolean compression = props.getContainerCompression();
        controller.containerMayCompress(compression != null ? compression
                : env.getProperty("server.compression.enabled", Boolean.class, Boolean.FALSE));
        return controller;
    }

    /**
     * Calls the proxy method without {@code RequestMappingHandlerAdapter}'s
     * per-request machinery where that is provably equivalent (see
     * {@link VesperaProxyHandlerAdapter}); {@code
     * vespera.bridge.fast-handler-adapter=false} turns it off.
     */
    @Bean
    @ConditionalOnBean(VesperaProxyController.class)
    @ConditionalOnProperty(prefix = "vespera.bridge", name = "fast-handler-adapter", havingValue = "true",
            matchIfMissing = true)
    @ConditionalOnMissingBean
    public VesperaProxyHandlerAdapter vesperaProxyHandlerAdapter(
            org.springframework.context.ApplicationContext context,
            ObjectProvider<VesperaProxyController> controllers,
            ObjectProvider<org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter>
                    adapters) {
        return new VesperaProxyHandlerAdapter(context, controllers, adapters);
    }

    /**
     * Writes ASYNC response bodies without a Rust {@code Content-Type} as-is,
     * so Spring's content negotiation does not invent one (SYNC / DIRECT
     * parity).
     */
    @Bean
    @ConditionalOnBean(VesperaProxyController.class)
    @ConditionalOnMissingBean
    public VesperaAsyncResponseBodyAdvice vesperaAsyncResponseBodyAdvice() {
        return new VesperaAsyncResponseBodyAdvice();
    }

    /**
     * {@code vespera.bridge.cors=rust} (default): route CORS preflights to
     * the proxy controller instead of Spring's built-in preflight handling,
     * so the Rust router (e.g. a {@code CorsLayer}) answers them.
     */
    @Bean
    @ConditionalOnBean(VesperaProxyController.class)
    @ConditionalOnProperty(prefix = "vespera.bridge", name = "cors", havingValue = "rust",
            matchIfMissing = true)
    @ConditionalOnMissingBean
    public VesperaPreflightHandlerMapping vesperaPreflightHandlerMapping(
            VesperaProxyController controller, VesperaBridgeProperties props,
            org.springframework.beans.factory.ListableBeanFactory beans,
            org.springframework.core.env.Environment env) {
        return new VesperaPreflightHandlerMapping(controller,
                props.proxyPathPatterns(SpringdocUiPaths.excludes(beans, env, false)));
    }

    /**
     * {@code vespera.bridge.include-patterns} / {@code exclude-patterns}:
     * narrows the proxy's {@code /**} request mapping so excluded paths fall
     * through to the rest of Spring MVC (other handlers, static resources,
     * {@code 404}). A no-op with the defaults. Invalid patterns fail startup.
     */
    @Bean
    @ConditionalOnBean(VesperaProxyController.class)
    @ConditionalOnMissingBean
    public VesperaProxyPathMappings vesperaProxyPathMappings(
            VesperaBridgeProperties props,
            ObjectProvider<org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerMapping>
                    handlerMappings,
            org.springframework.beans.factory.ListableBeanFactory beans,
            org.springframework.core.env.Environment env) {
        return new VesperaProxyPathMappings(
                props.proxyPathPatterns(SpringdocUiPaths.excludes(beans, env, false)), handlerMappings);
    }

    /**
     * {@code vespera.bridge.multipart-passthrough} (default {@code true}):
     * wrap the {@code multipartResolver} bean in a
     * {@link VesperaProxyMultipartResolver} so {@code DispatcherServlet}
     * leaves multipart requests the proxy handles unparsed (raw body to
     * Rust, no Spring multipart size limits); Spring controllers keep normal
     * multipart handling. Static: a {@code BeanPostProcessor}.
     */
    @Bean
    @ConditionalOnProperty(prefix = "vespera.bridge", name = "multipart-passthrough", havingValue = "true",
            matchIfMissing = true)
    public static VesperaProxyMultipartResolver.Installer vesperaProxyMultipartResolverInstaller() {
        return new VesperaProxyMultipartResolver.Installer();
    }

    /**
     * Log once at startup when no native library is loaded yet: until it is,
     * the proxy answers every request {@code 503} (see the
     * {@code vespera} health indicator with Spring Boot Actuator).
     */
    @Bean
    public org.springframework.boot.CommandLineRunner vesperaBridgeStartupCheck(
            org.springframework.beans.factory.ObjectProvider<VesperaProxyController> proxies) {
        return args -> {
            if (!VesperaBridge.isInitialized()) {
                org.slf4j.LoggerFactory.getLogger(VesperaBridgeAutoConfiguration.class).warn(
                        startupWarning(proxies.getIfAvailable() != null));
            }
        };
    }

    /**
     * The not-initialized startup WARN: names the proxy only when one exists
     * ({@code vespera.bridge.controller-enabled=false} leaves only
     * {@link VesperaClient}).
     */
    static String startupWarning(boolean proxy) {
        return VesperaBridgeCoreAutoConfiguration.startupWarning(proxy);
    }
}
