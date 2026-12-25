package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.management.ThreadMXBean;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.management.ManagementFactory;
import java.net.InetAddress;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.reactive.handler.AbstractHandlerMapping;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebHandler;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;
import reactor.netty.resources.LoopResources;

/**
 * What the WebFlux proxy allocates per request where it matters: on a real
 * reactor-netty server, on the event-loop thread and the streaming thread, for
 * requests as a client sends them ({@link ReactiveAllocationBudgetTest} uses a
 * mock exchange, whose headers and buffers cost something else).
 *
 * <p>Each budget is <em>net</em> of the server: the same request answered with
 * the same response by a plain WebFlux handler behind the same kind of
 * mapping, on the same event loop, is measured the same way and subtracted.
 * Both allocate about 10 KB, and the JIT takes hundreds of bytes off either
 * while the test runs, so they are measured in turns, the proxy last: a JIT
 * that is slow must not look like a proxy that allocates more.
 */
class ReactiveNettyAllocationBudgetTest {

    private static final String BODY = "{\"id\":42,\"name\":\"vespera\",\"tags\":[\"a\",\"b\",\"c\"]}";
    private static final int EVENTS = 40;
    private static final byte[] EVENT = "data: {\"n\":12345}\n\n".getBytes(StandardCharsets.US_ASCII);
    private static final String HEADERS = "Host: localhost\r\n"
            + "User-Agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36\r\n"
            + "Accept-Language: en-US,en;q=0.9,ko;q=0.8\r\n"
            + "Accept-Encoding: gzip, deflate, br\r\n"
            + "Cookie: session=abc123; theme=dark\r\n"
            + "X-Request-Id: bench-0001\r\n";

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    /** Rust without its cost: canned answers, a stream of {@value #EVENTS} events for {@code /many}. */
    private static final class CannedTransport implements VesperaReactiveProxyHandler.Transport {
        private final byte[] wire = responseWire(200,
                "{\"content-type\":\"application/json\",\"cache-control\":\"no-store\"}", BODY);
        private final CompletableFuture<byte[]> answer = CompletableFuture.completedFuture(wire);
        private final byte[] header = responseWire(200,
                "{\"content-type\":\"application/json\",\"cache-control\":\"no-store\"}", "");
        private final byte[] events = responseWire(200, "{\"content-type\":\"text/event-stream\"}", "");

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            return answer;
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body)
                throws IOException {
            boolean many = contains(wireRequest, "/many");
            if (many || contains(wireRequest, "/one")) {
                headerConsumer.accept(events);
                for (int i = many ? EVENTS : 1; i > 0; i--) {
                    body.write(EVENT);
                    body.flush();
                }
                return;
            }
            headerConsumer.accept(header);
            body.write(wire, header.length, wire.length - header.length);
        }

        private static boolean contains(byte[] wire, String path) {
            // The path is within the first bytes of the wire header; nothing is allocated.
            outer:
            for (int i = 4; i < 80; i++) {
                for (int j = 0; j < path.length(); j++) {
                    if (wire[i + j] != path.charAt(j)) {
                        continue outer;
                    }
                }
                return true;
            }
            return false;
        }
    }

    /** What an ordinary WebFlux handler does for the same exchange. */
    private static final class PlainHandler implements WebHandler {
        private final byte[] bytes = BODY.getBytes(StandardCharsets.UTF_8);

        @Override
        public Mono<Void> handle(ServerWebExchange exchange) {
            if (!"POST".equals(exchange.getRequest().getMethod().name())) {
                return write(exchange);
            }
            return DataBufferUtils.join(exchange.getRequest().getBody(), 1 << 20).flatMap(body -> {
                byte[] read = new byte[body.readableByteCount()];
                body.read(read);
                DataBufferUtils.release(body);
                return write(exchange);
            });
        }

        private Mono<Void> write(ServerWebExchange exchange) {
            var response = exchange.getResponse();
            response.setStatusCode(HttpStatusCode.valueOf(200));
            response.getHeaders().set("X-Request-Id", exchange.getRequest().getHeaders().getFirst("x-request-id"));
            response.getHeaders().add("content-type", "application/json");
            response.getHeaders().add("cache-control", "no-store");
            response.getHeaders().setContentLength(bytes.length);
            return response.writeWith(Mono.just(response.bufferFactory().wrap(bytes)));
        }
    }

    private static final class PlainMapping extends AbstractHandlerMapping {
        private final WebHandler handler = new PlainHandler();

        @Override
        protected Mono<?> getHandlerInternal(ServerWebExchange exchange) {
            return Mono.just(handler);
        }
    }

    private static ThreadMXBean allocations;
    private static VesperaStreamingExecutor streaming;
    private static LoopResources loop;
    private static AnnotationConfigApplicationContext[] contexts;
    private static Client proxy;
    private static Client plain;

    @BeforeAll
    static void start() throws Exception {
        Assumptions.assumeTrue(ManagementFactory.getThreadMXBean() instanceof ThreadMXBean bean
                && bean.isThreadAllocatedMemorySupported(), "thread allocation not supported");
        allocations = (ThreadMXBean) ManagementFactory.getThreadMXBean();
        allocations.setThreadAllocatedMemoryEnabled(true);
        streaming = new VesperaStreamingExecutor(1, 1);
        VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(), CorsHandling.RUST, new CannedTransport(), Schedulers.immediate(),
                streaming);
        loop = LoopResources.create("budget-loop", 1, true);
        contexts = new AnnotationConfigApplicationContext[] {
            new AnnotationConfigApplicationContext(), new AnnotationConfigApplicationContext()};
        contexts[0].registerBean(VesperaReactiveHandlerMapping.class,
                () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
        contexts[1].registerBean(PlainMapping.class);
        for (AnnotationConfigApplicationContext context : contexts) {
            context.register(WebFluxConfig.class);
            context.refresh();
        }
        proxy = new Client(contexts[0]);
        plain = new Client(contexts[1]);
    }

    @AfterAll
    static void stop() throws Exception {
        if (proxy != null) {
            proxy.close();
            plain.close();
            for (AnnotationConfigApplicationContext context : contexts) {
                context.close();
            }
            loop.dispose();
            streaming.close();
        }
    }

    /** One server and one keep-alive connection to it. */
    private static final class Client {
        private final DisposableServer server;
        private final Socket socket;
        private final byte[] buffer = new byte[1 << 16];

        Client(AnnotationConfigApplicationContext context) throws IOException {
            server = HttpServer.create().host("127.0.0.1").port(0).runOn(loop)
                    .handle(new ReactorHttpHandlerAdapter(WebHttpHandlerBuilder.applicationContext(context).build()))
                    .bindNow();
            socket = new Socket(InetAddress.getLoopbackAddress(), server.port());
            socket.setTcpNoDelay(true);
            socket.setSoTimeout(20_000);
        }

        /** Bytes per request on the server's threads: the smallest of several rounds after a warm-up. */
        long bytesPerRequest(String request, byte[] body, int warmup, int requests) throws IOException {
            byte[] head = request.getBytes(StandardCharsets.US_ASCII);
            byte[] sent = java.util.Arrays.copyOf(head, head.length + body.length);
            System.arraycopy(body, 0, sent, head.length, body.length);
            int answer = firstAnswer(sent);
            for (int i = 0; i < warmup; i++) {
                exchange(sent, answer);
            }
            long[] threads = Thread.getAllStackTraces().keySet().stream()
                    .filter(t -> t.getName().startsWith("budget-loop") || t.getName().startsWith("vespera-streaming"))
                    .mapToLong(Thread::getId).toArray();
            long best = Long.MAX_VALUE;
            for (int round = 0; round < AllocationBudget.ROUNDS; round++) {
                long before = allocated(threads);
                for (int i = 0; i < requests; i++) {
                    exchange(sent, answer);
                }
                best = Math.min(best, (allocated(threads) - before) / requests);
            }
            return best;
        }

        private static long allocated(long[] threads) {
            long total = 0;
            for (long bytes : allocations.getThreadAllocatedBytes(threads)) {
                total += Math.max(0, bytes);
            }
            return total;
        }

        /** The length of the (constant) response: its end is not parsed again in the measured loop. */
        private int firstAnswer(byte[] request) throws IOException {
            socket.getOutputStream().write(request);
            int size = 0;
            String text;
            do {
                size += socket.getInputStream().read(buffer, size, buffer.length - size);
                text = new String(buffer, 0, size, StandardCharsets.ISO_8859_1);
            } while (!(text.contains("chunked") ? text.endsWith("\r\n0\r\n\r\n") : text.endsWith("\r\n\r\n" + BODY)));
            assertTrue(text.startsWith("HTTP/1.1 200 "), text);
            return size;
        }

        private void exchange(byte[] request, int answer) throws IOException {
            socket.getOutputStream().write(request);
            InputStream in = socket.getInputStream();
            for (int left = answer; left > 0; ) {
                int read;
                try {
                    read = in.read(buffer, answer - left, left);
                } catch (SocketTimeoutException stalled) {
                    throw new AssertionError(stalled(answer - left, answer), stalled);
                }
                assertTrue(read > 0, "the connection closed");
                left -= read;
            }
        }

        /** What there was of an answer that did not come to its end, and what the server's threads were doing. */
        private String stalled(int received, int answer) {
            StringBuilder report = new StringBuilder("received ").append(received).append(" of ").append(answer)
                    .append(" bytes; streams in use: ").append(streaming.inUse())
                    .append(", queued: ").append(streaming.queuedTaskCount());
            Thread.getAllStackTraces().forEach((thread, stack) -> {
                if (thread.getName().startsWith("budget-loop") || thread.getName().startsWith("vespera-streaming")) {
                    report.append("\n").append(thread.getName());
                    for (StackTraceElement frame : stack) {
                        report.append("\n    ").append(frame);
                    }
                }
            });
            return report.append("\n").append(new String(buffer, 0, received, StandardCharsets.ISO_8859_1)).toString();
        }

        void close() throws IOException {
            socket.close();
            server.disposeNow();
        }
    }

    private static final byte[] NO_BODY = {};

    private static String request(String line, String accept) {
        return line + " HTTP/1.1\r\n" + HEADERS + "Accept: " + accept + "\r\n\r\n";
    }

    private static void net(String name, long measuredWhenWritten, String request, byte[] body) throws IOException {
        long gross = Long.MAX_VALUE;
        long server = Long.MAX_VALUE;
        for (int turn = 0; turn < 4; turn++) {
            server = Math.min(server, plain.bytesPerRequest(request, body, 1_000, 100));
            gross = Math.min(gross, proxy.bytesPerRequest(request, body, 1_000, 100));
        }
        AllocationBudget.assertWithin(name + " (net of a plain WebFlux handler)", measuredWhenWritten, gross - server);
    }

    @Test
    void bufferedGet() throws Exception {
        net("reactor-netty GET", 1_270, request("GET /api/users/42?page=1", "application/json"), NO_BODY);
    }

    /** {@code curl}, {@code fetch()}: answered through the streaming symbol, for a stream it might be. */
    @Test
    void implicitlyStreamedGet() throws Exception {
        net("reactor-netty GET with Accept: */*", 1_320, request("GET /api/users/42?page=1", "*/*"), NO_BODY);
    }

    @Test
    void deleteWithoutABody() throws Exception {
        net("reactor-netty DELETE", 1_070, request("DELETE /api/users/42", "application/json"), NO_BODY);
    }

    @Test
    void bufferedPostOfTwoKib() throws Exception {
        byte[] json = ServletProxyFakes.json2k();
        net("reactor-netty POST 2 KiB", 900, "POST /api/items HTTP/1.1\r\n" + HEADERS
                + "Accept: application/json\r\nContent-Type: application/json\r\nContent-Length: " + json.length
                + "\r\n\r\n", json);
    }

    /** One event of a running stream: its buffer, its flush group and what the server does to send it. */
    @Test
    void oneEventOfAStream() throws Exception {
        long many = proxy.bytesPerRequest(request("GET /many", "text/event-stream"), NO_BODY, 1_000, 100);
        long one = proxy.bytesPerRequest(request("GET /one", "text/event-stream"), NO_BODY, 1_000, 100);
        AllocationBudget.assertWithin("reactor-netty one server-sent event", 910, (many - one) / (EVENTS - 1));
    }
}
