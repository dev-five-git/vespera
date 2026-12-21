package com.devfive.vespera.bridge;

import com.sun.management.ThreadMXBean;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.management.ManagementFactory;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CompletableFuture;
import java.util.function.Supplier;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;

/**
 * Allocation / latency microbenchmark of the programmatic client over a fake
 * {@link VesperaClient.Transport} (canned wire response, no native library):
 * request building + encoding + response decoding, i.e. the Java-side cost of
 * one {@link VesperaClient} call.
 *
 * <p>Opt-in: {@code ./gradlew test --tests "*ClientAllocBench*" -Dvespera.bench=true};
 * compare the printed {@code VESPERA_CLIENT} lines before / after a change.
 */
@EnabledIfSystemProperty(named = "vespera.bench", matches = "true")
class ClientAllocBench {

    private static final int WARMUP = 20_000;
    private static final int MEASURE = 200_000;

    private static final byte[] RESPONSE = wire(
            "{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"application/json; charset=utf-8\","
                    + "\"x-request-id\":\"01HV2N3M4P5Q6R7S8T9V0W1X2Y\"},\"metadata\":{}}",
            "{\"id\":42,\"name\":\"alice\"}");

    private static final String JSON_16K = json16k();

    private static String json16k() {
        StringBuilder sb = new StringBuilder("{\"items\":[");
        int i = 0;
        while (sb.length() < 16 * 1024 - 64) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append("{\"id\":").append(i).append(",\"name\":\"item-").append(i).append("\"}");
            i++;
        }
        return sb.append("]}").toString();
    }

    private static byte[] wire(String header, String body) {
        byte[] h = header.getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        ByteBuffer buf = ByteBuffer.allocate(4 + h.length + b.length);
        buf.putInt(h.length).put(h).put(b);
        return buf.array();
    }

    /** Returns the canned response; sums the request length so the encode cannot be elided. */
    static class Canned implements VesperaClient.Transport {
        long sink;

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            sink += wireRequest.length;
            return RESPONSE.clone();
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            sink += wireRequest.length;
            return CompletableFuture.completedFuture(RESPONSE.clone());
        }

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) {
            throw new UnsupportedOperationException();
        }
    }

    private static ThreadMXBean threadMx() {
        java.lang.management.ThreadMXBean base = ManagementFactory.getThreadMXBean();
        Assumptions.assumeTrue(base instanceof ThreadMXBean, "no com.sun.management.ThreadMXBean");
        ThreadMXBean tmx = (ThreadMXBean) base;
        Assumptions.assumeTrue(tmx.isThreadAllocatedMemorySupported(), "thread allocation not supported");
        tmx.setThreadAllocatedMemoryEnabled(true);
        return tmx;
    }

    private static void run(String name, Supplier<Object> op) {
        ThreadMXBean tmx = threadMx();
        long tid = Thread.currentThread().getId();
        long bh = 0;
        for (int i = 0; i < WARMUP; i++) {
            bh += op.get().hashCode();
        }
        long before = tmx.getThreadAllocatedBytes(tid);
        long t0 = System.nanoTime();
        for (int i = 0; i < MEASURE; i++) {
            bh += op.get().hashCode();
        }
        long t1 = System.nanoTime();
        long after = tmx.getThreadAllocatedBytes(tid);
        System.out.printf("VESPERA_CLIENT %s bytes_per_op=%d ns_per_op=%d (bh=%d)%n",
                name, (after - before) / MEASURE, (t1 - t0) / MEASURE, bh & 1);
    }

    @Test
    void client_get_send() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        // The canned response alone (clone) is part of every op: report it separately.
        run("canned_response_clone", RESPONSE::clone);
        run("get_header_query_send", () -> client.get("/users/42")
                .header("Accept", "application/json")
                .header("x-trace-id", "abc-123")
                .query("page", 2)
                .query("q", "hello world")
                .send());
    }

    @Test
    void client_post_16k_json_send() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        run("post_16k_json_send", () -> client.post("/items").json(JSON_16K).send());
    }

    @Test
    void client_get_send_async() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        run("get_send_async_join", () -> client.get("/users/42")
                .header("Accept", "application/json")
                .sendAsync()
                .join());
    }

    /** The native shape: the future is still pending when sendAsync returns, completed later. */
    @Test
    void client_get_send_async_pending() {
        CompletableFuture<?>[] pending = new CompletableFuture<?>[1];
        VesperaClient client = new VesperaClient(new Canned() {
            @Override
            public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
                sink += wireRequest.length;
                CompletableFuture<byte[]> raw = new CompletableFuture<>();
                pending[0] = raw;
                return raw;
            }
        }, null);
        run("get_send_async_pending_then_complete", () -> {
            CompletableFuture<VesperaResponse> out = client.get("/users/42")
                    .header("Accept", "application/json")
                    .sendAsync();
            @SuppressWarnings("unchecked")
            CompletableFuture<byte[]> raw = (CompletableFuture<byte[]>) pending[0];
            raw.complete(RESPONSE.clone());
            return out.join();
        });
    }

    /** {@code text(String)}: a constant content type, a short ASCII body. */
    @Test
    void client_post_text_send() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        run("post_text_send", () -> client.post("/notes").text("hello world").send());
    }

    /** A Latin-1 but not ASCII text body (the optimistic ASCII write does not hold). */
    @Test
    void client_post_16k_latin1_json_send() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        String latin1 = JSON_16K.replace("item-7\"", "caf\u00e9-7\"");
        run("post_16k_latin1_json_send", () -> client.post("/items").json(latin1).send());
    }

    /** A body-less request with no query: the smallest builder. */
    @Test
    void client_get_plain_send() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        run("get_plain_send", () -> client.get("/users/42").send());
    }

    @Test
    void client_get_send_async_executor() {
        VesperaClient client = new VesperaClient(new Canned(), null);
        run("get_send_async_executor_join", () -> client.get("/users/42")
                .header("Accept", "application/json")
                .sendAsync(Runnable::run)
                .join());
    }

    /**
     * {@link #client_get_send_async_pending} with the future the native transport returns
     * (the bridge's own, which cancels its task without a dependent stage).
     */
    @Test
    void client_get_send_async_native_future() {
        CompletableFuture<?>[] pending = new CompletableFuture<?>[1];
        VesperaClient client = new VesperaClient(new Canned() {
            @Override
            public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
                sink += wireRequest.length;
                CompletableFuture<byte[]> raw = new AsyncDispatch.ListeningFuture(token -> true);
                pending[0] = raw;
                return raw;
            }
        }, null);
        run("get_send_async_native_future_then_complete", () -> {
            CompletableFuture<VesperaResponse> out = client.get("/users/42")
                    .header("Accept", "application/json")
                    .sendAsync();
            @SuppressWarnings("unchecked")
            CompletableFuture<byte[]> raw = (CompletableFuture<byte[]>) pending[0];
            raw.complete(RESPONSE.clone());
            return out.join();
        });
    }

    @Test
    void client_body_string() {
        VesperaResponse response = new VesperaClient(new Canned(), null).get("/x").send();
        run("body_string", response::bodyString);
    }
}
