package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.asyncDispatch;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.options;

import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.Executor;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.SpringVersion;
import org.springframework.http.HttpHeaders;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.mock.web.MockServletContext;
import org.springframework.test.web.servlet.MockMvc;
import org.springframework.test.web.servlet.MvcResult;
import org.springframework.test.web.servlet.setup.MockMvcBuilders;
import org.springframework.web.bind.annotation.CrossOrigin;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RestController;
import org.springframework.context.annotation.AnnotationConfigUtils;
import org.springframework.web.context.support.GenericWebApplicationContext;
import org.springframework.web.servlet.config.annotation.EnableWebMvc;

/**
 * {@link VesperaPreflightHandlerMapping} in a real Spring MVC context: a
 * preflight whose actual request a Java controller serves is answered by
 * Spring (with that controller's {@code @CrossOrigin}); every other owned
 * preflight reaches the proxy (here: {@code 503}, no native library).
 */
class PreflightRoutingTest {

    @Configuration(proxyBeanMethods = false)
    @EnableWebMvc
    static class MvcConfig {}

    @RestController
    static class JavaController {
        @CrossOrigin(origins = "https://java.example")
        @GetMapping("/java/x")
        String x() {
            return "java";
        }

        @CrossOrigin(origins = "https://java.example")
        @PostMapping(value = "/api/orders", consumes = "application/json")
        String order(@RequestBody String body) {
            return body;
        }

        @CrossOrigin(origins = "https://java.example")
        @PostMapping(value = "/api/keyed", headers = "X-Api=1")
        String keyed() {
            return "keyed";
        }
    }

    private final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
    private GenericWebApplicationContext ctx;

    @AfterEach
    void close() {
        if (ctx != null) {
            ctx.close();
        }
    }

    /** A proxy subclass that adds its own {@code @CrossOrigin} handler method next to the inherited catch-all. */
    static class SpecialProxy extends VesperaProxyController {
        SpecialProxy(AppNameResolver appResolver, DispatchModeResolver modeResolver, Executor executor,
                boolean directRetry, long maxRequest, long maxResponse, String requestIdHeader,
                List<DispatchObserver> observers) {
            super(appResolver, modeResolver, executor, directRetry, maxRequest, maxResponse,
                    requestIdHeader, observers);
        }

        @CrossOrigin(origins = "https://special.example")
        @GetMapping("/special/x")
        String special() {
            return "special";
        }
    }

    private MockMvc mvc(ProxyPathPatterns patterns) {
        return mvc(patterns, false);
    }

    private MockMvc mvc(ProxyPathPatterns patterns, boolean subclassWithOwnMethod) {
        AppNameResolver app = request -> AppNameResolver.DEFAULT_APP;
        DispatchModeResolver mode = request -> DispatchMode.SYNC;
        List<DispatchObserver> observers = List.of(events::add);
        return mvc(patterns, subclassWithOwnMethod
                ? new SpecialProxy(app, mode, Runnable::run, true, 1024, 1024, null, observers)
                : new VesperaProxyController(app, mode, Runnable::run, true, 1024, 1024, null, observers));
    }

    private MockMvc mvc(ProxyPathPatterns patterns, VesperaProxyController proxy) {
        // Close the previous context so a second call in one test does not leak it.
        if (ctx != null) {
            ctx.close();
        }
        ctx = new GenericWebApplicationContext();
        AnnotationConfigUtils.registerAnnotationConfigProcessors(ctx);
        ctx.setServletContext(new MockServletContext());
        ctx.registerBean(MvcConfig.class);
        ctx.registerBean(JavaController.class);
        ctx.registerBean(VesperaAsyncResponseBodyAdvice.class);
        if (proxy instanceof SpecialProxy special) {
            ctx.registerBean(SpecialProxy.class, () -> special);
        } else {
            ctx.registerBean(VesperaProxyController.class, () -> proxy);
        }
        ctx.registerBean(VesperaPreflightHandlerMapping.class,
                () -> new VesperaPreflightHandlerMapping(proxy, patterns));
        ctx.refresh();
        return MockMvcBuilders.webAppContextSetup(ctx).build();
    }

    /**
     * A subclass of the proxy controller that declares its own {@code @CrossOrigin} method
     * is not the proxy's catch-all: its preflight is Spring's, not Rust's. The proxy method
     * is recognised by name and signature, not by the bean's type alone.
     */
    @Test
    void preflightForAMethodOnAProxySubclassIsAnsweredBySpring() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults(), true);
        MockHttpServletResponse special = preflight(mvc, "/special/x", "https://special.example", "GET");
        assertEquals(200, special.getStatus());
        assertEquals("https://special.example", special.getHeader(HttpHeaders.ACCESS_CONTROL_ALLOW_ORIGIN));
        assertTrue(events.isEmpty(), "the proxy never ran");

        // The inherited catch-all on the same subclass bean still goes to Rust.
        assertEquals(503, preflight(mvc, "/rust/x", "https://a.example", "GET").getStatus());
        assertEquals(1, events.size());
    }

    /**
     * Spring's own status for an unmapped CORS preflight, pinned per Framework
     * major (6.2 answers 403, 7 answers 200), as the reactive preflight test does.
     */
    private static int springUnmappedPreflightStatus() {
        String version = SpringVersion.getVersion();
        if (version.startsWith("6.")) {
            return 403;
        }
        if (version.startsWith("7.")) {
            return 200;
        }
        throw new AssertionError("no pinned unmapped preflight status for Spring " + version);
    }

    private static MockHttpServletResponse preflight(MockMvc mvc, String path, String origin, String method)
            throws Exception {
        return mvc.perform(options(path)
                        .header(HttpHeaders.ORIGIN, origin)
                        .header(HttpHeaders.ACCESS_CONTROL_REQUEST_METHOD, method))
                .andReturn().getResponse();
    }

    @Test
    void preflightForAJavaEndpointIsAnsweredBySpring() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults());
        MockHttpServletResponse allowed = preflight(mvc, "/java/x", "https://java.example", "GET");
        assertEquals(200, allowed.getStatus());
        assertEquals("https://java.example", allowed.getHeader(HttpHeaders.ACCESS_CONTROL_ALLOW_ORIGIN));
        MockHttpServletResponse foreign = preflight(mvc, "/java/x", "https://evil.example", "GET");
        assertEquals(403, foreign.getStatus(), "Spring applies the @CrossOrigin policy");
        assertTrue(events.isEmpty(), "the proxy never ran");
    }

    /**
     * A preflight carries none of the actual request's headers, so Spring's
     * preflight matching skips {@code consumes} / {@code headers}; the
     * lookup must too, or the proxy's catch-all would win.
     */
    @Test
    void preflightForAJavaEndpointWithConsumesOrHeadersConditionsIsAnsweredBySpring() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults());
        for (String path : List.of("/api/orders", "/api/keyed")) {
            MockHttpServletResponse allowed = mvc.perform(options(path)
                            .header(HttpHeaders.ORIGIN, "https://java.example")
                            .header(HttpHeaders.ACCESS_CONTROL_REQUEST_METHOD, "POST")
                            .header(HttpHeaders.ACCESS_CONTROL_REQUEST_HEADERS, "content-type, x-api"))
                    .andReturn().getResponse();
            assertEquals(200, allowed.getStatus(), path);
            assertEquals("https://java.example", allowed.getHeader(HttpHeaders.ACCESS_CONTROL_ALLOW_ORIGIN), path);
            assertEquals(403, preflight(mvc, path, "https://evil.example", "POST").getStatus(),
                    "Spring applies the @CrossOrigin policy to " + path);
        }
        assertTrue(events.isEmpty(), "the proxy never ran");

        // A method only the proxy serves on the same path still goes to Rust.
        assertEquals(503, preflight(mvc, "/api/orders", "https://a.example", "PUT").getStatus());
        assertEquals(1, events.size());
    }

    @Test
    void preflightForARustPathStillReachesTheProxy() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults());
        MockHttpServletResponse rust = preflight(mvc, "/users", "https://a.example", "PUT");
        assertEquals(503, rust.getStatus(), "proxied (no native library in this test)");
        assertNull(rust.getHeader(HttpHeaders.ACCESS_CONTROL_ALLOW_ORIGIN));
        assertEquals(1, events.size());
        assertEquals("OPTIONS", events.get(0).method());

        // Same path as the Java endpoint, but a method only the proxy serves:
        // the actual POST goes to Rust, so its preflight does too.
        assertEquals(503, preflight(mvc, "/java/x", "https://a.example", "POST").getStatus());
        assertEquals(2, events.size());
    }

    /**
     * The answer of an {@code ASYNC} dispatch is not there yet when
     * {@code FrameworkServlet.doOptions} looks for an {@code Allow} header, so that
     * one names every method the servlet knows: Rust's own replaces it.
     */
    @Test
    void anAsyncPreflightSaysWhatRustAllows() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults(), AsyncAnswerTest.proxy(
                AsyncAnswerTest.wire(405, "{\"allow\":\"GET,HEAD\",\"x-rust\":\"1\"}", "")));
        MvcResult started = mvc.perform(options("/users")
                        .header(HttpHeaders.ORIGIN, "https://a.example")
                        .header(HttpHeaders.ACCESS_CONTROL_REQUEST_METHOD, "PUT"))
                .andReturn();
        assertTrue(started.getRequest().isAsyncStarted());
        MockHttpServletResponse response = mvc.perform(asyncDispatch(started)).andReturn().getResponse();
        assertEquals(405, response.getStatus());
        assertEquals(List.of("GET,HEAD"), response.getHeaders(HttpHeaders.ALLOW));
        assertEquals("1", response.getHeader("x-rust"));
    }

    /**
     * The proxy declares no {@code consumes} condition: a malformed
     * {@code Content-Type} is Rust's business, not a Spring {@code 415}.
     */
    @Test
    void malformedContentTypeStillReachesTheProxy() throws Exception {
        MockMvc mvc = mvc(ProxyPathPatterns.defaults());
        for (String contentType : List.of("json", "application/", ";;")) {
            MockHttpServletResponse response = mvc.perform(
                            org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post("/rust/items")
                                    .header(HttpHeaders.CONTENT_TYPE, contentType)
                                    .content("{}"))
                    .andReturn().getResponse();
            assertEquals(503, response.getStatus(), contentType + ": proxied (no native library in this test)");
        }
        assertEquals(3, events.size());
    }

    @Test
    void preflightOutsideTheProxiedSpaceIsLeftToSpring() throws Exception {
        MockMvc mvc = mvc(new ProxyPathPatterns(List.of("/api/**"), List.of()));
        MockHttpServletResponse unmapped = preflight(mvc, "/other", "https://a.example", "GET");
        // Spring answers an unmapped preflight itself (no handler, no CORS config): its status
        // and no Allow-Origin, never a proxied Rust answer.
        assertEquals(springUnmappedPreflightStatus(), unmapped.getStatus(), "Spring " + SpringVersion.getVersion());
        assertNull(unmapped.getHeader(HttpHeaders.ACCESS_CONTROL_ALLOW_ORIGIN));
        assertTrue(events.isEmpty());
    }
}
