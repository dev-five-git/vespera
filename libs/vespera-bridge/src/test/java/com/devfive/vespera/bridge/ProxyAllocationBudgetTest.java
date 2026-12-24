package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.web.method.HandlerMethod;

/**
 * Allocation budget of the servlet proxy: one request through
 * the real {@link VesperaProxyController#proxy} entry points with the native
 * call replaced by a copy of a canned wire response
 * ({@link ServletProxyFakes#cannedDirect}, {@link #CANNED}), for a 12-header browser
 * {@code GET} and a 2 KiB JSON {@code POST}. Request ids are on (the
 * autoconfigured default), no observer is registered.
 *
 * <p>This is the regression gate of the proxy-layer allocation work: the
 * benches that measured it ({@code bench/ProxyPathBench.java}, the demo's
 * {@code ControllerPathBenchTest}) are opt-in and run in no CI workflow.
 */
class ProxyAllocationBudgetTest {

    private static final byte[] GET_BODY = "{\"status\":\"ok\",\"uptime\":123456}".getBytes(StandardCharsets.UTF_8);
    private static final byte[] JSON_2K = ServletProxyFakes.json2k();

    private static final byte[] GET_WIRE = ServletProxyFakes.wire(
            "\"content-type\":\"application/json\",\"content-length\":\"" + GET_BODY.length + "\","
                    + "\"vary\":\"origin\",\"cache-control\":\"no-store\","
                    + "\"x-content-type-options\":\"nosniff\",\"x-trace-span\":\"7f3a9c1e2b4d\"",
            GET_BODY);
    private static final byte[] POST_WIRE = ServletProxyFakes.wire(
            "\"content-type\":\"application/json\",\"x-content-type-options\":\"nosniff\","
                    + "\"content-length\":\"" + JSON_2K.length + "\"",
            JSON_2K);

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    private static VesperaProxyController controller(byte[] cannedWire, DispatchObserver... observers) {
        return new VesperaProxyController(request -> null, new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(observers), null, null, ServletProxyFakes.cannedDirect(cannedWire), true);
    }

    /** The native calls of the other modes: a canned answer, the request body read to its end. */
    private static final ProxyNatives CANNED = new ProxyNatives() {
        private final byte[] head = Arrays.copyOf(GET_WIRE, GET_WIRE.length - GET_BODY.length);
        private final byte[] sink = new byte[4096];

        @Override
        public byte[] sync(byte[] wire, boolean virtual) {
            return GET_WIRE;
        }

        @Override
        public CompletableFuture<byte[]> async(byte[] wire) {
            throw new AssertionError();
        }

        @Override
        public void stream(byte[] wire, Consumer<byte[]> header, OutputStream body) throws IOException {
            header.accept(head);
            body.write(GET_BODY, 0, GET_BODY.length);
            body.flush();
        }

        @Override
        public void streamBoth(byte[] wire, Consumer<byte[]> header, InputStream request, OutputStream body)
                throws IOException {
            while (request.read(sink, 0, sink.length) >= 0) {
                // Rust pulls the body.
            }
            stream(wire, header, body);
        }
    };

    private static VesperaProxyController controller(DispatchMode mode) {
        return new VesperaProxyController(request -> null, request -> mode, Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(), null, null, ServletProxyFakes.cannedDirect(GET_WIRE), CANNED, true);
    }

    /**
     * {@code GET} through the fast handler adapter's entry point (the
     * container's response): the request-id UUID (when the JIT keeps it) and
     * its String, its MDC entry, the response wrapper, the exchange (which is
     * the header source), the request shape and one response header value.
     */
    @Test
    void directGetThroughTheFastAdapter() throws Exception {
        VesperaProxyController controller = controller(GET_WIRE);
        ServletProxyFakes.Request request = new ServletProxyFakes.Request(
                "GET", "/api/status", ServletProxyFakes.BROWSER_HEADERS, null, null);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        AllocationBudget.assertWithin("servlet DIRECT GET (fast adapter)", 384,
                () -> controller.proxyContainerResponse(request, response.recycle()));
        assertEquals(200, response.status);
        assertEquals(6, response.headers, "5 Rust headers (content-length is proxy-owned) + the request id");
    }

    /**
     * What a request adds that is not the plain browser one must not add
     * garbage: an application's own header names (the lower-case spelling of
     * each is learned), more headers than the duplicate scan covers, a
     * context path with a prefix-mapped {@code DispatcherServlet}.
     */
    @Test
    void ownHeaderNamesAndAServletPrefixCostNothingMore() throws Exception {
        String[][] own = Arrays.copyOf(ServletProxyFakes.BROWSER_HEADERS, ServletProxyFakes.BROWSER_HEADERS.length + 4);
        String[] names = {"X-Tenant-Id", "X-Client-Build", "X-Correlation-Token", "X-Feature-Flags"};
        for (int i = 0; i < names.length; i++) {
            own[ServletProxyFakes.BROWSER_HEADERS.length + i] = new String[] {names[i], "v" + i};
        }
        String[][] many = Arrays.copyOf(own, 40);
        for (int i = own.length; i < many.length; i++) {
            many[i] = new String[] {"X-Extra-" + (char) ('A' + i - own.length), "e" + i};
        }
        ServletProxyFakes.Request[] requests = {
            new ServletProxyFakes.Request("GET", "/api/status", own, null, null),
            new ServletProxyFakes.Request("GET", "/api/status", many, null, null),
            new ServletProxyFakes.Request("GET", "/shop/api/v1/status", ServletProxyFakes.BROWSER_HEADERS, null, null)
                    .below("/shop", "/api/v1")};
        String[] what = {"own header names", "40 headers", "context path + servlet prefix"};
        // Below a prefix the forwarded path is a String of its own, and so is the path without the context path.
        int[] budgets = {384, 384, 488};
        for (int i = 0; i < requests.length; i++) {
            VesperaProxyController controller = controller(GET_WIRE);
            ServletProxyFakes.Request request = requests[i];
            ServletProxyFakes.Response response = new ServletProxyFakes.Response();
            AllocationBudget.assertWithin("servlet DIRECT GET, " + what[i], budgets[i],
                    () -> controller.proxyContainerResponse(request, response.recycle()));
            assertEquals(200, response.status);
        }
    }

    /** The modes that write through a stream: one object for the header callback, the sink and the native call. */
    @Test
    void theOtherSynchronousModes() throws Exception {
        ServletProxyFakes.Request get = new ServletProxyFakes.Request(
                "GET", "/api/status", ServletProxyFakes.BROWSER_HEADERS, null, null);
        ServletProxyFakes.Request post = new ServletProxyFakes.Request(
                "POST", "/api/items", ServletProxyFakes.BROWSER_HEADERS, "application/json", JSON_2K);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        VesperaProxyController sync = controller(DispatchMode.SYNC);
        AllocationBudget.assertWithin("servlet SYNC GET", 1392,
                () -> sync.proxyContainerResponse(get, response.recycle()));
        VesperaProxyController streaming = controller(DispatchMode.STREAMING);
        AllocationBudget.assertWithin("servlet STREAMING GET", 1440,
                () -> streaming.proxyContainerResponse(get, response.recycle()));
        AllocationBudget.assertWithin("servlet STREAMING POST 2 KiB", 3584,
                () -> streaming.proxyContainerResponse(post.rewind(), response.recycle()));
        VesperaProxyController both = controller(DispatchMode.BIDIRECTIONAL_STREAMING);
        AllocationBudget.assertWithin("servlet BIDIRECTIONAL_STREAMING POST 2 KiB", 1536,
                () -> both.proxyContainerResponse(post.rewind(), response.recycle()));
        assertEquals(200, response.status);
        assertEquals(0, response.out.bytes % GET_BODY.length, "whole bodies");
    }

    /**
     * Counted in objects: a budget leaves 12 %, which one or two more of them
     * fit in. With the client's own request id nothing is left that the JIT may
     * or may not remove, so these numbers are the same on every tier.
     */
    @Test
    void aPlainRequestAllocatesTheseObjectsAndNoOther() throws Exception {
        String[][] headers = Arrays.copyOf(
                ServletProxyFakes.BROWSER_HEADERS, ServletProxyFakes.BROWSER_HEADERS.length + 1);
        headers[headers.length - 1] = new String[] {"X-Request-Id", "0af7651916cd43dd"};
        ServletProxyFakes.Request get = new ServletProxyFakes.Request("GET", "/api/status", headers, null, null);
        ServletProxyFakes.Request post =
                new ServletProxyFakes.Request("POST", "/api/items", headers, "application/json", JSON_2K);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();

        // The response wrapper 64, the exchange 88, the request shape 24, the MDC entry 40, and
        // 56 for the value of the one response header the wire reader does not know.
        VesperaProxyController direct = controller(GET_WIRE);
        noMoreThan("DIRECT GET", 272, AllocationBudget.bytesPerOp(
                () -> direct.proxyContainerResponse(get, response.recycle())));
        // An observer (Micrometer's, with the actuator) costs its event 48.
        VesperaProxyController observed = controller(GET_WIRE, event -> assertEquals(200, event.status()));
        noMoreThan("DIRECT GET, one observer", 320, AllocationBudget.bytesPerOp(
                () -> observed.proxyContainerResponse(get, response.recycle())));
        // Without such a header, with the body source 48.
        VesperaProxyController directPost = controller(POST_WIRE);
        noMoreThan("DIRECT POST 2 KiB", 264, AllocationBudget.bytesPerOp(
                () -> directPost.proxyContainerResponse(post.rewind(), response.recycle())));

        VesperaProxyController syncMode = controller(DispatchMode.SYNC);
        long sync = AllocationBudget.bytesPerOp(() -> syncMode.proxyContainerResponse(get, response.recycle()));
        VesperaProxyController streamingMode = controller(DispatchMode.STREAMING);
        long streaming = AllocationBudget.bytesPerOp(
                () -> streamingMode.proxyContainerResponse(get, response.recycle()));
        VesperaProxyController bothMode = controller(DispatchMode.BIDIRECTIONAL_STREAMING);
        long both = AllocationBudget.bytesPerOp(() -> bothMode.proxyContainerResponse(get, response.recycle()));
        noMoreThan("STREAMING over SYNC (the sink)", 48, streaming - sync);
        noMoreThan("BIDIRECTIONAL_STREAMING over STREAMING (the gate)", 40, both - streaming);
    }

    /** Asked per multipart request and per preflight. */
    @Test
    void recognisingTheProxysHandlerMethodAllocatesNothing() throws Exception {
        HandlerMethod proxy = new HandlerMethod(controller(GET_WIRE), VesperaPreflightHandlerMapping.proxyMethod());
        assertTrue(VesperaProxyPathMappings.isProxyMethod(proxy));
        noMoreThan("isProxyMethod", 0, AllocationBudget.bytesPerOp(
                () -> VesperaProxyPathMappings.isProxyMethod(proxy)));
    }

    /** Less than the smallest object there is above {@code objects}. */
    private static void noMoreThan(String name, long objects, long measured) {
        if (Boolean.getBoolean("vespera.allocBudget.print")) {
            System.out.println("VESPERA_BUDGET servlet objects, " + name + " " + measured);
        }
        assertTrue(measured < objects + 16, name + " allocates " + measured + " bytes per request instead of "
                + objects + ": one more object, or a larger one");
    }

    /** The same request through the public handler method (what RequestMappingHandlerAdapter calls). */
    @Test
    void directGetThroughTheHandlerMethod() throws Exception {
        VesperaProxyController controller = controller(GET_WIRE);
        ServletProxyFakes.Request request = new ServletProxyFakes.Request(
                "GET", "/api/status", ServletProxyFakes.BROWSER_HEADERS, null, null);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        AllocationBudget.assertWithin("servlet DIRECT GET (handler method)", 384,
                () -> controller.proxy(request, response.recycle()));
        assertEquals(200, response.status);
    }

    /**
     * A 2 KiB JSON {@code POST}: the GET's objects plus the body source, and no
     * body-sized array (2,464 bytes per request while the body was read into
     * one): the servlet stream is copied into the pooled direct request buffer
     * through the per-thread scratch, or by the container itself on Servlet 6.1.
     */
    @Test
    void directPostOfTwoKib() throws Exception {
        VesperaProxyController controller = controller(POST_WIRE);
        ServletProxyFakes.Request request = new ServletProxyFakes.Request(
                "POST", "/api/items", ServletProxyFakes.BROWSER_HEADERS, "application/json", JSON_2K);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        AllocationBudget.assertWithin("servlet DIRECT POST 2 KiB (fast adapter)", 376,
                () -> controller.proxyContainerResponse(request.rewind(), response.recycle()));
        assertEquals(200, response.status);
        assertEquals(JSON_2K.length, response.out.bytes / (AllocationBudget.WARMUP
                + (long) AllocationBudget.ROUNDS * AllocationBudget.OPS), "every response body was written");
    }
}
