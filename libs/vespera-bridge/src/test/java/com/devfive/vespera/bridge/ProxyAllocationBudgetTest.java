package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.nio.charset.StandardCharsets;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * Allocation budget of the servlet proxy's DIRECT path: one request through
 * the real {@link VesperaProxyController#proxy} entry points with the native
 * call replaced by a copy of a canned wire response
 * ({@link ServletProxyFakes#cannedDirect}), for a 12-header browser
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

    private static VesperaProxyController controller(byte[] cannedWire) {
        return new VesperaProxyController(request -> null, new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(), null, null, ServletProxyFakes.cannedDirect(cannedWire), true);
    }

    /**
     * {@code GET} through the fast handler adapter's entry point (the
     * container's response): the request-id UUID and its String, the response
     * wrapper + its stream, the exchange, the header source and the six
     * response header Strings.
     */
    @Test
    void directGetThroughTheFastAdapter() throws Exception {
        VesperaProxyController controller = controller(GET_WIRE);
        ServletProxyFakes.Request request = new ServletProxyFakes.Request(
                "GET", "/api/status", ServletProxyFakes.BROWSER_HEADERS, null, null);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        AllocationBudget.assertWithin("servlet DIRECT GET (fast adapter)", 512,
                () -> controller.proxyContainerResponse(request, response.recycle()));
        assertEquals(200, response.status);
        assertEquals(6, response.headers, "5 Rust headers (content-length is proxy-owned) + the request id");
    }

    /** The same request through the public handler method (what RequestMappingHandlerAdapter calls). */
    @Test
    void directGetThroughTheHandlerMethod() throws Exception {
        VesperaProxyController controller = controller(GET_WIRE);
        ServletProxyFakes.Request request = new ServletProxyFakes.Request(
                "GET", "/api/status", ServletProxyFakes.BROWSER_HEADERS, null, null);
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        AllocationBudget.assertWithin("servlet DIRECT GET (handler method)", 488,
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
        AllocationBudget.assertWithin("servlet DIRECT POST 2 KiB (fast adapter)", 456,
                () -> controller.proxyContainerResponse(request.rewind(), response.recycle()));
        assertEquals(200, response.status);
        assertEquals(JSON_2K.length, response.out.bytes / (AllocationBudget.WARMUP
                + (long) AllocationBudget.ROUNDS * AllocationBudget.OPS), "every response body was written");
    }
}
