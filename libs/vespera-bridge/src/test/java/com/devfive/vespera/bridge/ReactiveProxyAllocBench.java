package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;

import com.sun.management.ThreadMXBean;
import java.io.BufferedInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.management.ManagementFactory;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.core.scheduler.Schedulers;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;

/**
 * Per-request allocation + latency harness for the WebFlux proxy on a real
 * reactor-netty server with a fake native transport (canned wire response):
 * bytes allocated per request on the SERVER-side threads only
 * ({@code reactor-http-*} event loops, {@code parallel-*} completion,
 * {@code vespera-streaming-*}) via {@code ThreadMXBean.getThreadAllocatedBytes},
 * and client round-trip ns/op (a keep-alive raw-socket client on the test
 * thread, not counted). The reactor-netty HTTP codec's own allocations are in
 * every figure and constant across bridge changes.
 *
 * <p>Opt-in: {@code ./gradlew test --tests "*ReactiveProxyAllocBench*" -Dvespera.bench=true};
 * compare the printed {@code VESPERA_REACTIVE_ALLOC} lines before vs after.
 */
@EnabledIfSystemProperty(named = "vespera.bench", matches = "true")
class ReactiveProxyAllocBench {

    private static final int WARMUP = 3_000;
    private static final int MEASURE = 10_000;
    private static final int SSE_EVENTS = 100;
    private static final int MULTI_BYTES = 64 * 1024;
    private static final int MULTI_PART_BYTES = 4 * 1024;
    private static final int BIG_CHUNKS = 64;

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    /** Lean fake: canned buffered response, canned stream; records nothing. */
    static final class CannedTransport implements VesperaReactiveProxyHandler.Transport {
        final byte[] buffered = responseWire(200,
                "{\"content-type\":\"application/json\",\"cache-control\":\"no-store\"}",
                "{\"id\":42,\"name\":\"vespera\",\"tags\":[\"a\",\"b\",\"c\"]}");
        final byte[] sseHeader = responseWire(200, "{\"content-type\":\"text/event-stream\"}", "");
        final byte[] event = "data: {\"n\":12345}\n\n".getBytes(StandardCharsets.UTF_8);
        /** An implicit GET whose 64 KiB body (declared Content-Length) arrives in 4 KiB writes. */
        final byte[] multiHeader = responseWire(200,
                "{\"content-type\":\"application/json\",\"content-length\":\"" + MULTI_BYTES + "\"}", "");
        final byte[] multiPart = new byte[MULTI_PART_BYTES];
        final byte[] ndjsonHeader = responseWire(200, "{\"content-type\":\"application/x-ndjson\"}", "");
        /** One native streaming chunk (the default 256 KiB). */
        final byte[] bigChunk = new byte[256 * 1024];

        CannedTransport() {
            java.util.Arrays.fill(multiPart, (byte) 'x');
            java.util.Arrays.fill(bigChunk, (byte) 'y');
        }

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            return CompletableFuture.completedFuture(buffered);
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body)
                throws IOException {
            if (indexOf(wireRequest, "/api/big") >= 0) {
                // A large explicit stream: ready 256 KiB chunks, no flush hint between them.
                headerConsumer.accept(ndjsonHeader);
                for (int i = 0; i < BIG_CHUNKS; i++) {
                    body.write(bigChunk);
                }
                return;
            }
            if (indexOf(wireRequest, "/api/multi") >= 0) {
                headerConsumer.accept(multiHeader);
                for (int i = 0; i < MULTI_BYTES / MULTI_PART_BYTES; i++) {
                    body.write(multiPart);
                }
                return;
            }
            if (wireRequest.length > 0 && indexOf(wireRequest, "event-stream") >= 0) {
                headerConsumer.accept(sseHeader);
                for (int i = 0; i < SSE_EVENTS; i++) {
                    body.write(event);
                    body.flush();
                }
                return;
            }
            // An implicitly streamed GET with an in-memory body: header, one write, no hint.
            int len = java.nio.ByteBuffer.wrap(buffered).getInt();
            headerConsumer.accept(java.util.Arrays.copyOf(buffered, 4 + len));
            body.write(buffered, 4 + len, buffered.length - 4 - len);
        }

        private static int indexOf(byte[] haystack, String needle) {
            byte[] n = needle.getBytes(StandardCharsets.US_ASCII);
            outer:
            for (int i = 0; i + n.length <= Math.min(haystack.length, 4096); i++) {
                for (int j = 0; j < n.length; j++) {
                    if (haystack[i + j] != n[j]) {
                        continue outer;
                    }
                }
                return i;
            }
            return -1;
        }
    }

    private static AnnotationConfigApplicationContext ctx;
    private static DisposableServer server;
    private static VesperaStreamingExecutor streaming;

    @BeforeAll
    static void start() {
        streaming = new VesperaStreamingExecutor(4, 64);
        VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(), CorsHandling.RUST, new CannedTransport(), Schedulers.parallel(),
                streaming);
        ctx = new AnnotationConfigApplicationContext();
        ctx.register(WebFluxConfig.class);
        ctx.registerBean(VesperaReactiveHandlerMapping.class,
                () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
        ctx.refresh();
        ReactorHttpHandlerAdapter adapter =
                new ReactorHttpHandlerAdapter(WebHttpHandlerBuilder.applicationContext(ctx).build());
        server = HttpServer.create().host("127.0.0.1").port(0).handle(adapter).bindNow();
    }

    @AfterAll
    static void stop() {
        server.disposeNow();
        ctx.close();
        streaming.close();
    }

    private static final String BROWSER_HEADERS = "Host: localhost\r\n"
            + "User-Agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36\r\n"
            + "Accept-Language: en-US,en;q=0.9,ko;q=0.8\r\n"
            + "Accept-Encoding: gzip, deflate, br\r\n"
            + "Cookie: session=abc123; theme=dark\r\n"
            + "X-Request-Id: bench-0001\r\n";

    @Test
    void getAcceptJson() throws Exception {
        run("GET Accept: application/json", ("GET /api/users/42?page=1 HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: application/json\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void getBrowserAccept() throws Exception {
        run("GET Accept: browser (implicit streaming)", ("GET /api/users/42 HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,"
                + "*/*;q=0.8\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void getNoAccept() throws Exception {
        run("GET no Accept (implicit streaming)", ("GET /api/users/42 HTTP/1.1\r\n" + BROWSER_HEADERS
                + "\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void post2KiBJson() throws Exception {
        StringBuilder json = new StringBuilder("{\"items\":[");
        while (json.length() < 2040) {
            json.append("{\"k\":\"value\"},");
        }
        json.setLength(json.length() - 1);
        json.append("]}");
        byte[] body = json.toString().getBytes(StandardCharsets.UTF_8);
        byte[] head = ("POST /api/items HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: application/json\r\nContent-Type: application/json\r\nContent-Length: "
                + body.length + "\r\n\r\n").getBytes(StandardCharsets.US_ASCII);
        byte[] request = new byte[head.length + body.length];
        System.arraycopy(head, 0, request, 0, head.length);
        System.arraycopy(body, 0, request, head.length, body.length);
        run("POST 2 KiB JSON", request);
    }

    @Test
    void sse100Events() throws Exception {
        run("SSE 100 events", ("GET /api/events HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: text/event-stream\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void deleteWithoutBody() throws Exception {
        // No Content-Length on an unsafe method: the body is read (and comes back empty), the
        // path an HTTP/2 GET without a length takes too.
        run("DELETE no body (body read, empty)", ("DELETE /api/users/42 HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: application/json\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void implicitGetInManyWrites() throws Exception {
        run("GET implicit 64 KiB in 4 KiB writes", ("GET /api/multi HTTP/1.1\r\n" + BROWSER_HEADERS
                + "\r\n").getBytes(StandardCharsets.US_ASCII));
    }

    @Test
    void ndjson16MiB() throws Exception {
        run("NDJSON 16 MiB in 256 KiB chunks", ("GET /api/big HTTP/1.1\r\n" + BROWSER_HEADERS
                + "Accept: application/x-ndjson\r\n\r\n").getBytes(StandardCharsets.US_ASCII), 30, 150);
    }

    private static void run(String label, byte[] request) throws Exception {
        run(label, request, WARMUP, MEASURE);
    }

    private static void run(String label, byte[] request, int warmup, int measure) throws Exception {
        ThreadMXBean tmx = threadMx();
        try (Socket socket = new Socket(InetAddress.getLoopbackAddress(), server.port())) {
            socket.setTcpNoDelay(true);
            OutputStream out = socket.getOutputStream();
            InputStream in = new BufferedInputStream(socket.getInputStream(), 1 << 16);
            for (int i = 0; i < warmup; i++) {
                assertEquals(200, roundTrip(out, in, request));
            }
            System.gc();
            Thread.sleep(200);
            long before = serverAllocated(tmx);
            long start = System.nanoTime();
            for (int i = 0; i < measure; i++) {
                roundTrip(out, in, request);
            }
            long nanos = System.nanoTime() - start;
            Thread.sleep(100); // let completions (doFinally, observers) settle
            long bytes = serverAllocated(tmx) - before;
            System.out.printf("VESPERA_REACTIVE_ALLOC %-42s bytes/op=%8d  ns/op=%8d%n",
                    label, bytes / measure, nanos / measure);
        }
    }

    /** Bytes allocated so far by the server-side threads (event loops, completion, streaming). */
    private static long serverAllocated(ThreadMXBean tmx) {
        long total = 0;
        for (Thread thread : Thread.getAllStackTraces().keySet()) {
            String name = thread.getName();
            if (name.startsWith("reactor-http") || name.startsWith("parallel-")
                    || name.startsWith("vespera-streaming")) {
                long allocated = tmx.getThreadAllocatedBytes(thread.getId());
                if (allocated > 0) {
                    total += allocated;
                }
            }
        }
        return total;
    }

    /** One HTTP/1.1 keep-alive exchange; returns the status. Reads Content-Length or chunked bodies. */
    private static int roundTrip(OutputStream out, InputStream in, byte[] request) throws IOException {
        out.write(request);
        out.flush();
        String status = readLine(in);
        int code = Integer.parseInt(status.substring(9, 12));
        long contentLength = -1;
        boolean chunked = false;
        for (String line = readLine(in); !line.isEmpty(); line = readLine(in)) {
            int colon = line.indexOf(':');
            String name = line.substring(0, colon).trim();
            String value = line.substring(colon + 1).trim();
            if (name.equalsIgnoreCase("content-length")) {
                contentLength = Long.parseLong(value);
            } else if (name.equalsIgnoreCase("transfer-encoding") && value.equalsIgnoreCase("chunked")) {
                chunked = true;
            }
        }
        if (chunked) {
            while (true) {
                int size = Integer.parseInt(readLine(in).trim(), 16);
                skip(in, size);
                readLine(in);
                if (size == 0) {
                    break;
                }
            }
        } else if (contentLength > 0) {
            skip(in, contentLength);
        }
        return code;
    }

    private static void skip(InputStream in, long n) throws IOException {
        while (n > 0) {
            long skipped = in.skip(n);
            if (skipped <= 0) {
                if (in.read() < 0) {
                    throw new IOException("eof");
                }
                skipped = 1;
            }
            n -= skipped;
        }
    }

    private static String readLine(InputStream in) throws IOException {
        StringBuilder line = new StringBuilder();
        for (int c = in.read(); c != '\n'; c = in.read()) {
            if (c < 0) {
                throw new IOException("eof");
            }
            if (c != '\r') {
                line.append((char) c);
            }
        }
        return line.toString();
    }

    private static ThreadMXBean threadMx() {
        java.lang.management.ThreadMXBean base = ManagementFactory.getThreadMXBean();
        Assumptions.assumeTrue(base instanceof ThreadMXBean, "non-HotSpot JVM");
        ThreadMXBean tmx = (ThreadMXBean) base;
        Assumptions.assumeTrue(tmx.isThreadAllocatedMemorySupported(), "thread allocation not supported");
        if (!tmx.isThreadAllocatedMemoryEnabled()) {
            tmx.setThreadAllocatedMemoryEnabled(true);
        }
        return tmx;
    }
}
