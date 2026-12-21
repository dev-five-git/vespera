package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.IOException;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;
import org.springframework.context.annotation.AnnotationConfigUtils;
import org.springframework.context.annotation.Configuration;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.mock.web.MockServletContext;
import org.springframework.test.web.servlet.MockMvc;
import org.springframework.test.web.servlet.MvcResult;
import org.springframework.test.web.servlet.setup.MockMvcBuilders;
import org.springframework.web.bind.annotation.ControllerAdvice;
import org.springframework.web.bind.annotation.ExceptionHandler;
import org.springframework.web.bind.annotation.InitBinder;
import org.springframework.web.bind.annotation.ModelAttribute;
import org.springframework.web.context.support.GenericWebApplicationContext;
import org.springframework.web.method.HandlerMethod;
import org.springframework.web.servlet.HandlerExecutionChain;
import org.springframework.web.servlet.HandlerInterceptor;
import org.springframework.web.servlet.HandlerMapping;
import org.springframework.web.servlet.ModelAndView;
import org.springframework.web.servlet.config.annotation.CorsRegistry;
import org.springframework.web.servlet.config.annotation.EnableWebMvc;
import org.springframework.web.servlet.config.annotation.InterceptorRegistry;
import org.springframework.web.servlet.config.annotation.WebMvcConfigurer;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerAdapter;
import org.springframework.web.servlet.mvc.method.annotation.RequestMappingHandlerMapping;

/**
 * {@link VesperaProxyHandlerAdapter} in a real Spring MVC context (runs on both
 * supported Spring lines: {@code test} and {@code testBoot3}). No native
 * library is loaded, so the proxy answers its own {@code 503} — through the
 * whole DispatcherServlet path. Every observable (status, body, headers,
 * interceptor calls, matched pattern, CORS, the exception an
 * {@code @ExceptionHandler} sees) must be the same with and without the
 * shortcut.
 */
class VesperaProxyHandlerAdapterTest {

    /** What the interceptor and the exception handler saw, per request. */
    static final List<String> SEEN = new CopyOnWriteArrayList<>();

    @Configuration(proxyBeanMethods = false)
    @EnableWebMvc
    static class MvcConfig implements WebMvcConfigurer {
        @Override
        public void addInterceptors(InterceptorRegistry registry) {
            registry.addInterceptor(new HandlerInterceptor() {
                @Override
                public boolean preHandle(HttpServletRequest request, HttpServletResponse response,
                        Object handler) {
                    SEEN.add("pre " + name(handler) + " pattern="
                            + request.getAttribute(HandlerMapping.BEST_MATCHING_PATTERN_ATTRIBUTE));
                    return true;
                }

                @Override
                public void postHandle(HttpServletRequest request, HttpServletResponse response,
                        Object handler, ModelAndView modelAndView) {
                    SEEN.add("post " + name(handler) + " mav=" + modelAndView);
                }

                @Override
                public void afterCompletion(HttpServletRequest request, HttpServletResponse response,
                        Object handler, Exception ex) {
                    SEEN.add("after " + name(handler) + " ex=" + (ex == null ? null : ex.getClass().getName())
                            + " async=" + request.isAsyncStarted());
                }
            });
        }

        @Override
        public void addCorsMappings(CorsRegistry registry) {
            registry.addMapping("/**").allowedOrigins("https://app.example");
        }
    }

    private static String name(Object handler) {
        return handler instanceof HandlerMethod method ? method.getMethod().getName() : String.valueOf(handler);
    }

    @ControllerAdvice
    static class ErrorAdvice {
        @ExceptionHandler(IOException.class)
        void onIo(IOException failure, HttpServletResponse response) {
            SEEN.add("handled " + failure.getClass().getName() + ": " + failure.getMessage());
            response.setStatus(299);
        }

        // Never runs for the proxy (no argument is bound): does not disable the shortcut.
        @InitBinder
        void binder() {
            SEEN.add("initBinder");
        }
    }

    @ControllerAdvice
    static class ModelAdvice {
        @ModelAttribute("x")
        String x() {
            SEEN.add("modelAttribute");
            return "x";
        }
    }

    private GenericWebApplicationContext ctx;

    @AfterEach
    void close() {
        SEEN.clear();
        if (ctx != null) {
            ctx.close();
        }
    }

    private GenericWebApplicationContext context(boolean fast, DispatchModeResolver resolver,
            Class<?> advice, Consumer<GenericWebApplicationContext> extra) {
        if (ctx != null) {
            ctx.close();
        }
        ctx = new GenericWebApplicationContext();
        AnnotationConfigUtils.registerAnnotationConfigProcessors(ctx);
        ctx.setServletContext(new MockServletContext());
        ctx.registerBean(MvcConfig.class);
        ctx.registerBean(advice);
        VesperaProxyController proxy = new VesperaProxyController(
                request -> null, resolver, Runnable::run, true, 1024, 1024, null, List.of());
        ctx.registerBean(VesperaProxyController.class, () -> proxy);
        if (fast) {
            ctx.registerBean(VesperaProxyHandlerAdapter.class, () -> new VesperaProxyHandlerAdapter(
                    ctx, ctx.getBeanProvider(VesperaProxyController.class),
                    ctx.getBeanProvider(RequestMappingHandlerAdapter.class)));
        }
        extra.accept(ctx);
        ctx.refresh();
        return ctx;
    }

    private GenericWebApplicationContext context(boolean fast) {
        return context(fast, new SmartDispatchModeResolver(), ErrorAdvice.class, c -> { });
    }

    private record Outcome(int status, String body, Map<String, String> headers, List<String> seen) {}

    private Outcome call(boolean fast, MockHttpServletRequestCustomizer request) throws Exception {
        MockMvc mvc = MockMvcBuilders.webAppContextSetup(context(fast)).build();
        SEEN.clear();
        MvcResult result = mvc.perform(request.build()).andReturn();
        MockHttpServletResponse response = result.getResponse();
        Map<String, String> headers = new java.util.TreeMap<>();
        for (String header : response.getHeaderNames()) {
            headers.put(header, String.join(",", response.getHeaders(header)));
        }
        return new Outcome(response.getStatus(), response.getContentAsString(), headers, List.copyOf(SEEN));
    }

    @FunctionalInterface
    interface MockHttpServletRequestCustomizer {
        org.springframework.test.web.servlet.RequestBuilder build();
    }

    @Test
    void enabledByDefaultAndChosenForTheProxyHandler() throws Exception {
        GenericWebApplicationContext context = context(true);
        VesperaProxyHandlerAdapter adapter = context.getBean(VesperaProxyHandlerAdapter.class);
        assertTrue(adapter.enabled());
        HandlerExecutionChain chain = context.getBean(RequestMappingHandlerMapping.class)
                .getHandler(new MockHttpServletRequest("GET", "/anything"));
        assertNotNull(chain);
        assertTrue(adapter.supports(chain.getHandler()));
        assertFalse(adapter.supports(new Object()));
        assertEquals(-1, adapter.getLastModified(new MockHttpServletRequest(), chain.getHandler()));
    }

    @Test
    void sameObservablesWithAndWithoutTheShortcut() throws Exception {
        for (MockHttpServletRequestCustomizer request : List.<MockHttpServletRequestCustomizer>of(
                () -> get("/health"),
                () -> post("/orders").contentType("application/json").content("{\"a\":1}"),
                () -> get("/cors").header("Origin", "https://app.example"))) {
            Outcome slow = call(false, request);
            Outcome fast = call(true, request);
            assertEquals(slow, fast);
            assertEquals(503, fast.status());
            assertTrue(fast.headers().containsKey("Content-Type"), fast.headers().toString());
        }
        Outcome cors = call(true, () -> get("/cors").header("Origin", "https://app.example"));
        assertEquals("https://app.example", cors.headers().get("Access-Control-Allow-Origin"));
        assertEquals(List.of("pre proxy pattern=/**", "post proxy mav=null",
                "after proxy ex=null async=false"), cors.seen());
    }

    /**
     * A failed write surfaces as Spring's AsyncRequestNotUsableException in both
     * modes: through Spring's lifecycle response wrapper without the shortcut,
     * through the proxy's own {@link ProxyOutputStream} with it.
     */
    @Test
    void exceptionHandlerSeesTheSameFailure() throws Exception {
        for (boolean fast : new boolean[] {false, true}) {
            GenericWebApplicationContext context = context(fast);
            org.springframework.web.servlet.DispatcherServlet servlet =
                    new org.springframework.web.servlet.DispatcherServlet(context);
            servlet.init(new org.springframework.mock.web.MockServletConfig(context.getServletContext()));
            SEEN.clear();
            MockHttpServletResponse response = new MockHttpServletResponse() {
                @Override
                public ServletOutputStream getOutputStream() {
                    return new ServletOutputStream() {
                        @Override
                        public void write(int b) throws IOException {
                            throw new IOException("Broken pipe");
                        }

                        @Override
                        public void write(byte[] b, int off, int len) throws IOException {
                            throw new IOException("Broken pipe");
                        }

                        @Override
                        public boolean isReady() {
                            return true;
                        }

                        @Override
                        public void setWriteListener(WriteListener listener) {
                        }
                    };
                }
            };
            servlet.service(new MockHttpServletRequest(context.getServletContext(), "GET", "/x"), response);
            assertEquals(List.of("pre proxy pattern=/**",
                    "handled org.springframework.web.context.request.async.AsyncRequestNotUsableException: "
                            + "ServletOutputStream failed to write: Broken pipe",
                    "after proxy ex=null async=false"), List.copyOf(SEEN), "fast=" + fast);
            servlet.destroy();
        }
    }

    @Test
    void disabledForACustomResolverThatMayChooseAsync() {
        GenericWebApplicationContext context = context(true, request -> DispatchMode.SYNC,
                ErrorAdvice.class, c -> { });
        assertFalse(context.getBean(VesperaProxyHandlerAdapter.class).enabled());
    }

    @Test
    void enabledForTheBidirectionalBuiltIn() {
        GenericWebApplicationContext context = context(true, new BidirectionalStreamingDispatchModeResolver(),
                ErrorAdvice.class, c -> { });
        assertTrue(context.getBean(VesperaProxyHandlerAdapter.class).enabled());
    }

    @Test
    void disabledByAnApplicableModelAttributeAdvice() throws Exception {
        GenericWebApplicationContext context = context(true, new SmartDispatchModeResolver(),
                ModelAdvice.class, c -> { });
        assertFalse(context.getBean(VesperaProxyHandlerAdapter.class).enabled());
        // ...so the handler-method adapter still runs the @ModelAttribute method.
        MockMvcBuilders.webAppContextSetup(context).build().perform(get("/x"));
        assertTrue(SEEN.contains("modelAttribute"), SEEN.toString());
    }

    @Test
    void disabledByNonDefaultHandlerAdapterSettings() {
        List<Consumer<RequestMappingHandlerAdapter>> settings = List.of(
                adapter -> adapter.setCacheSeconds(10),
                adapter -> adapter.setRequireSession(true),
                adapter -> adapter.setSupportedMethods("GET"),
                adapter -> adapter.setVaryByRequestHeaders("Accept"),
                adapter -> adapter.setCacheControl(org.springframework.http.CacheControl.noCache()),
                adapter -> adapter.setSynchronizeOnSession(true));
        for (Consumer<RequestMappingHandlerAdapter> setting : settings) {
            RequestMappingHandlerAdapter adapter = new RequestMappingHandlerAdapter();
            assertTrue(VesperaProxyHandlerAdapter.hasDefaultSettings(adapter));
            setting.accept(adapter);
            assertFalse(VesperaProxyHandlerAdapter.hasDefaultSettings(adapter));
        }
        assertSame(Boolean.FALSE, VesperaProxyHandlerAdapter.synchronizeOnSession(new RequestMappingHandlerAdapter()));
    }

    /** A user's adapter subclass (tenant context, auditing around the invocation) is never bypassed. */
    static class AuditingHandlerAdapter extends RequestMappingHandlerAdapter {
        @Override
        protected ModelAndView invokeHandlerMethod(HttpServletRequest request,
                HttpServletResponse response, HandlerMethod handlerMethod) throws Exception {
            SEEN.add("audited " + handlerMethod.getMethod().getName());
            return super.invokeHandlerMethod(request, response, handlerMethod);
        }
    }

    @Test
    void disabledByAHandlerAdapterSubclassBeanWhichThenStillRuns() throws Exception {
        GenericWebApplicationContext context = context(true, new SmartDispatchModeResolver(),
                ErrorAdvice.class, c -> c.registerBean("auditingAdapter", AuditingHandlerAdapter.class,
                        () -> {
                            AuditingHandlerAdapter auditing = new AuditingHandlerAdapter();
                            auditing.setOrder(-1);
                            return auditing;
                        }));
        VesperaProxyHandlerAdapter adapter = context.getBean(VesperaProxyHandlerAdapter.class);
        assertFalse(adapter.enabled());
        String refusal = adapter.refusal(context.getBean(VesperaProxyController.class));
        assertTrue(refusal.contains("is a subclass") && refusal.contains("AuditingHandlerAdapter"), refusal);
        MockMvc mvc = MockMvcBuilders.webAppContextSetup(context).build();
        SEEN.clear();
        assertEquals(503, mvc.perform(get("/health")).andReturn().getResponse().getStatus());
        assertTrue(SEEN.contains("audited proxy"), SEEN.toString());
    }

    /** A HandlerAdapter of the application's own (not a handler-method adapter subclass) that takes handler methods. */
    static final class DelegatingHandlerAdapter
            implements org.springframework.web.servlet.HandlerAdapter, org.springframework.core.Ordered {
        private final org.springframework.beans.factory.ObjectProvider<RequestMappingHandlerAdapter> delegate;

        DelegatingHandlerAdapter(org.springframework.beans.factory.ObjectProvider<RequestMappingHandlerAdapter> delegate) {
            this.delegate = delegate;
        }

        @Override
        public boolean supports(Object handler) {
            return handler instanceof org.springframework.web.method.HandlerMethod;
        }

        @Override
        public org.springframework.web.servlet.ModelAndView handle(jakarta.servlet.http.HttpServletRequest request,
                jakarta.servlet.http.HttpServletResponse response, Object handler) throws Exception {
            SEEN.add("delegating adapter");
            return delegate.getObject().handle(request, response, handler);
        }

        /** Spring Framework 6.x {@code HandlerAdapter#getLastModified} (removed in 7). */
        public long getLastModified(jakarta.servlet.http.HttpServletRequest request, Object handler) {
            return -1;
        }

        @Override
        public int getOrder() {
            return 10; // after the fast adapter (0), before the handler-method adapter
        }
    }

    /**
     * The application's own adapter serves handler methods today (it comes
     * before the handler-method adapter): the shortcut must not take the
     * proxy away from it.
     */
    @Test
    void disabledByAnotherHandlerAdapterThatSupportsHandlerMethodsWhichThenStillRuns() throws Exception {
        GenericWebApplicationContext context = context(true, new SmartDispatchModeResolver(),
                ErrorAdvice.class, c -> c.registerBean("delegatingAdapter", DelegatingHandlerAdapter.class,
                        () -> new DelegatingHandlerAdapter(c.getBeanProvider(RequestMappingHandlerAdapter.class))));
        VesperaProxyHandlerAdapter adapter = context.getBean(VesperaProxyHandlerAdapter.class);
        assertFalse(adapter.enabled());
        String refusal = adapter.refusal(context.getBean(VesperaProxyController.class));
        assertTrue(refusal.contains("also supports the proxy's handler method")
                && refusal.contains("DelegatingHandlerAdapter"), refusal);
        MockMvc mvc = MockMvcBuilders.webAppContextSetup(context).build();
        SEEN.clear();
        assertEquals(503, mvc.perform(get("/health")).andReturn().getResponse().getStatus());
        assertTrue(SEEN.contains("delegating adapter"), SEEN.toString());
    }

    @Test
    void disabledWhenTheProxyArgumentsAreNotResolvedBySpringsOwnResolvers() {
        GenericWebApplicationContext context = context(true);
        VesperaProxyHandlerAdapter adapter = context.getBean(VesperaProxyHandlerAdapter.class);
        VesperaProxyController proxy = context.getBean(VesperaProxyController.class);
        RequestMappingHandlerAdapter standard = context.getBean(RequestMappingHandlerAdapter.class);
        assertTrue(adapter.resolvesProxyArgumentsLikeSpring(standard, proxy));

        // Custom resolvers a user ADDS come after Spring's: still equivalent.
        org.springframework.web.method.support.HandlerMethodArgumentResolver wrapping =
                new org.springframework.web.method.support.HandlerMethodArgumentResolver() {
                    @Override
                    public boolean supportsParameter(org.springframework.core.MethodParameter parameter) {
                        return true;
                    }

                    @Override
                    public Object resolveArgument(org.springframework.core.MethodParameter parameter,
                            org.springframework.web.method.support.ModelAndViewContainer mav,
                            org.springframework.web.context.request.NativeWebRequest webRequest,
                            org.springframework.web.bind.support.WebDataBinderFactory binderFactory) {
                        return null;
                    }
                };
        RequestMappingHandlerAdapter added = new RequestMappingHandlerAdapter();
        added.setCustomArgumentResolvers(List.of(wrapping));
        added.setApplicationContext(context);
        added.afterPropertiesSet();
        assertTrue(adapter.resolvesProxyArgumentsLikeSpring(added, proxy));

        // A REPLACED list may hand the proxy something else: not equivalent.
        RequestMappingHandlerAdapter replaced = new RequestMappingHandlerAdapter();
        replaced.setArgumentResolvers(List.of(wrapping));
        replaced.setApplicationContext(context);
        replaced.afterPropertiesSet();
        assertFalse(adapter.resolvesProxyArgumentsLikeSpring(replaced, proxy));
        // Not initialised yet (no resolver list): not provably equivalent.
        assertFalse(adapter.resolvesProxyArgumentsLikeSpring(new RequestMappingHandlerAdapter(), proxy));
    }

    @Test
    void disabledForAControllerSubclass() {
        VesperaProxyHandlerAdapter adapter = new VesperaProxyHandlerAdapter(null, null, null);
        VesperaProxyController subclass = new VesperaProxyController(
                request -> null, new SmartDispatchModeResolver()) { };
        assertNotNull(adapter.refusal(subclass));
        assertNotNull(adapter.refusal(null));
    }

    @Test
    void autoconfiguredUnlessTurnedOff() {
        WebApplicationContextRunner runner = new WebApplicationContextRunner()
                .withConfiguration(AutoConfigurations.of(
                        VesperaBridgeCoreAutoConfiguration.class, VesperaBridgeAutoConfiguration.class));
        runner.run(context -> assertEquals(1,
                context.getBeanNamesForType(VesperaProxyHandlerAdapter.class).length));
        runner.withPropertyValues("vespera.bridge.fast-handler-adapter=false").run(context -> assertEquals(0,
                context.getBeanNamesForType(VesperaProxyHandlerAdapter.class).length));
    }

    /**
     * The audit's aside: a plain (non-CORS) {@code OPTIONS} never reaches the
     * proxy. {@code @RequestMapping("/**")} declares no methods, which Spring
     * does not match for OPTIONS ("handled transparently",
     * RequestMethodsRequestCondition); Spring's own HttpOptionsHandler answers
     * with an {@code Allow} header — with or without the shortcut.
     */
    @Test
    void plainOptionsIsAnsweredBySpringNotTheProxy() throws Exception {
        for (boolean fast : new boolean[] {false, true}) {
            Outcome outcome = call(fast,
                    () -> org.springframework.test.web.servlet.request.MockMvcRequestBuilders.options("/health"));
            assertEquals(200, outcome.status(), "fast=" + fast);
            assertNotNull(outcome.headers().get("Allow"), outcome.headers().toString());
            assertTrue(outcome.seen().stream().noneMatch(line -> line.startsWith("pre proxy")),
                    outcome.seen().toString());
        }
    }
}
