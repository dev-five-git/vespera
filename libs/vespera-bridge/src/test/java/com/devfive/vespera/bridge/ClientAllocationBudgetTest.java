package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CompletableFuture;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * Allocation budget of the programmatic client ({@link VesperaClient}): a
 * {@code GET} with two headers and two query parameters and a 2 KiB JSON
 * {@code POST}, each built, sent ({@code send()}, the SYNC path) and decoded
 * into a {@link VesperaResponse}, over a fake transport that hands back one
 * shared wire response (so the transport itself allocates nothing).
 *
 * <p>What a request allocates: the request builder and its header / query
 * state, the wire request array (header + body), and the response object over
 * the wire bytes. The response body is not copied.
 */
class ClientAllocationBudgetTest {

    private static final byte[] RESPONSE = wire(
            "{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"application/json; charset=utf-8\","
                    + "\"x-request-id\":\"01HV2N3M4P5Q6R7S8T9V0W1X2Y\"},\"metadata\":{}}",
            "{\"id\":42,\"name\":\"alice\"}");
    private static final String JSON_2K = new String(ServletProxyFakes.json2k(), StandardCharsets.UTF_8);

    private static byte[] wire(String header, String body) {
        byte[] h = header.getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        ByteBuffer buf = ByteBuffer.allocate(4 + h.length + b.length);
        buf.putInt(h.length).put(h).put(b);
        return buf.array();
    }

    /** Hands back the shared response; sums the request length so the encode cannot be elided. */
    private static final class Canned implements VesperaClient.Transport {
        long requestBytes;

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            requestBytes += wireRequest.length;
            return RESPONSE;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            throw new AssertionError("the budgeted requests use send()");
        }

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) {
            throw new AssertionError("the budgeted requests use send()");
        }
    }

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    private int status;

    @Test
    void getWithHeadersAndQuery() throws Exception {
        Canned transport = new Canned();
        VesperaClient client = new VesperaClient(transport, null);
        AllocationBudget.assertWithin("client GET with 2 headers + 2 query parameters", 1_320,
                () -> status = client.get("/users/42")
                        .header("Accept", "application/json")
                        .header("x-trace-id", "abc-123")
                        .query("page", 2)
                        .query("q", "hello world")
                        .send()
                        .status());
        assertEquals(200, status);
    }

    @Test
    void postOfTwoKibJson() throws Exception {
        Canned transport = new Canned();
        VesperaClient client = new VesperaClient(transport, null);
        AllocationBudget.assertWithin("client POST 2 KiB JSON", 3_120,
                () -> status = client.post("/items").json(JSON_2K).send().status());
        assertEquals(200, status);
    }
}
