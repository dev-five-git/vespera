package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.io.ByteArrayInputStream;
import java.io.IOException;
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
 * the wire bytes. The response body is not copied. {@code sendAsync()} adds the
 * caller's future; a streamed upload has the native side write its response
 * into Java, into an array of the size of what it writes.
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
        AllocationBudget.assertWithin("client GET with 2 headers + 2 query parameters", 1_020,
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
        AllocationBudget.assertWithin("client POST 2 KiB JSON", 2_920,
                () -> status = client.post("/items").json(JSON_2K).send().status());
        assertEquals(200, status);
    }

    /** A native side that answers {@code sendAsync()} (at once, or on demand) and reads streamed uploads. */
    private static final class Other implements VesperaClient.Transport {
        final CompletableFuture<byte[]> answered = CompletableFuture.completedFuture(RESPONSE);
        final int headerEnd = 4 + ByteBuffer.wrap(RESPONSE).getInt();
        final byte[] header = java.util.Arrays.copyOf(RESPONSE, headerEnd);
        final byte[] upload = new byte[8192];
        boolean later;
        CompletableFuture<byte[]> running;

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            throw new AssertionError("not a synchronous send");
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            running = later ? new AsyncDispatch.ListeningFuture(token -> true) : answered;
            return running;
        }

        @Override
        public byte[] dispatchStreaming(byte[] requestHeader, InputStream in, OutputStream out) throws IOException {
            while (in.read(upload) >= 0) {
                // Rust reads the body
            }
            out.write(RESPONSE, headerEnd, RESPONSE.length - headerEnd);
            return header;
        }
    }

    @Test
    void sendAsyncAnsweredAtOnce() throws Exception {
        VesperaClient client = new VesperaClient(new Other(), null);
        AllocationBudget.assertWithin("client sendAsync GET, answered at once", 840,
                () -> status = client.get("/users/42").sendAsync().join().status());
        assertEquals(200, status);
    }

    @Test
    void sendAsyncAnsweredLater() throws Exception {
        Other transport = new Other();
        transport.later = true;
        VesperaClient client = new VesperaClient(transport, null);
        AllocationBudget.assertWithin("client sendAsync GET, answered later", 880, () -> {
            CompletableFuture<VesperaResponse> response = client.get("/users/42").sendAsync();
            transport.running.complete(RESPONSE);
            status = response.join().status();
        });
        assertEquals(200, status);
    }

    @Test
    void streamedUploadWithASmallResponse() throws Exception {
        VesperaClient client = new VesperaClient(new Other(), null);
        ByteArrayInputStream upload = new ByteArrayInputStream(ServletProxyFakes.json2k());
        AllocationBudget.assertWithin("client POST of an InputStream", 1_220, () -> {
            upload.reset();
            status = client.post("/items").body(upload, "application/json").send().status();
        });
        assertEquals(200, status);
    }
}
