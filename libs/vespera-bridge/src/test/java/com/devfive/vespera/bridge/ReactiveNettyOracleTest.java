package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Queue;
import java.util.Random;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Consumer;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebHandler;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * The proxy next to an ordinary WebFlux handler that performs the same logical
 * exchange, both on real reactor-netty servers: one generated corpus of raw
 * HTTP/1.1 requests (methods, framings, repeated and odd headers, pipelining)
 * goes to both, and the answers must be the same, status line, header fields
 * and body bytes.
 *
 * <p>Every answer describes the request it belongs to, so equal answers also
 * mean that Rust received what the handler did. "Rust" is a fake transport that
 * answers from the wire request alone: at once, later from another thread, or
 * as a stream of any write and flush sequence.
 */
class ReactiveNettyOracleTest {

    private static final Set<String> HOP_BY_HOP = Set.of("connection", "keep-alive", "proxy-authenticate",
            "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade");

    /** The logical response, chosen by the query of the request; the body starts with what was received. */
    private record Answer(int status, String type, List<String[]> fields, byte[] body, int seed) {

        static Answer of(String method, String target, Map<String, String> headers, byte[] received) {
            StringBuilder text = new StringBuilder(method).append(' ').append(target).append('\n');
            headers.forEach((name, value) -> text.append(name).append('=').append(value).append('\n'));
            text.append(received.length).append(' ').append(Arrays.hashCode(received));
            int seed = 0;
            int status = 200;
            int size = -1;
            String type = "application/json";
            int query = target.indexOf('?');
            for (String part : (query < 0 ? "" : target.substring(query + 1)).split("&")) {
                if (part.startsWith("status=")) {
                    status = Integer.parseInt(part.substring(7));
                } else if (part.startsWith("size=")) {
                    size = Integer.parseInt(part.substring(5));
                } else if (part.startsWith("seed=")) {
                    seed = Integer.parseInt(part.substring(5));
                } else if (part.startsWith("type=")) {
                    type = part.substring(5);
                }
            }
            byte[] body = text.toString().getBytes(StandardCharsets.UTF_8);
            if (size >= 0) {
                int described = body.length;
                body = Arrays.copyOf(body, size);
                for (int i = described; i < size; i++) {
                    body[i] = (byte) ('a' + i % 26);
                }
            }
            List<String[]> fields = new ArrayList<>();
            Random random = new Random(seed);
            if (random.nextBoolean()) {
                fields.add(new String[] {"set-cookie", "a=1; Path=/"});
                fields.add(new String[] {"set-cookie", "b=2"});
            }
            if (random.nextBoolean()) {
                fields.add(new String[] {"cache-control", "no-store"});
                fields.add(new String[] {"x-empty", ""});
            }
            if (random.nextInt(4) == 0) {
                fields.add(new String[] {"x-latin", "caf\u00e9"});
            }
            return new Answer(status, type, fields, body, seed);
        }

        boolean permitsBody() {
            return status != 204 && status != 205 && status != 304;
        }

        boolean isEventStream() {
            return type.equals("text/event-stream");
        }

        /** What Rust answers: the header with hop-by-hop fields that stay behind, then the body. */
        byte[] wire() {
            StringBuilder json = new StringBuilder("{\"content-type\":\"").append(type).append('"');
            List<String> cookies = new ArrayList<>();
            for (String[] field : fields) {
                if (field[0].equals("set-cookie")) {
                    cookies.add('"' + field[1] + '"');
                } else {
                    json.append(",\"").append(field[0]).append("\":\"").append(field[1]).append('"');
                }
            }
            if (!cookies.isEmpty()) {
                json.append(",\"set-cookie\":[").append(String.join(",", cookies)).append(']');
            }
            if (seed % 3 == 0) {
                json.append(",\"content-length\":\"").append(body.length).append('"');
            }
            if (seed % 5 == 0) {
                json.append(",\"x-hop\":\"1\",\"connection\":\"x-hop\",\"keep-alive\":\"timeout=5\"");
            }
            byte[] header = ReactiveTestSupport.responseWire(status, json.append('}').toString(), "");
            byte[] wire = Arrays.copyOf(header, header.length + body.length);
            System.arraycopy(body, 0, wire, header.length, body.length);
            return wire;
        }
    }

    /** The answer computed from the wire request only. */
    private static final class Rust implements VesperaReactiveProxyHandler.Transport, AutoCloseable {
        private final ExecutorService tokio = Executors.newSingleThreadExecutor(task -> {
            Thread thread = new Thread(task, "tokio");
            thread.setDaemon(true);
            return thread;
        });
        final Queue<String> wrongThreads = new ConcurrentLinkedQueue<>();

        private static Answer answer(byte[] wire) {
            JsonNode header = ReactiveTestSupport.header(wire);
            int body = 4 + ByteBuffer.wrap(wire).getInt();
            Map<String, String> fields = new TreeMap<>();
            header.path("headers").fields()
                    .forEachRemaining(field -> fields.put(field.getKey(), field.getValue().asText()));
            assertEquals("http", header.path("scheme").asText());
            assertTrue(header.path("remote_addr").asText().startsWith("127.0.0.1:"));
            return Answer.of(header.path("method").asText(), header.path("path").asText(), fields,
                    Arrays.copyOfRange(wire, body, wire.length));
        }

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            Answer answer = answer(wireRequest);
            if (answer.seed % 2 == 0) {
                return CompletableFuture.completedFuture(answer.wire());
            }
            return CompletableFuture.supplyAsync(answer::wire, tokio);
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body)
                throws IOException {
            // The call blocks: never on an event loop, nor on a thread Reactor counts on.
            if (!Thread.currentThread().getName().startsWith("vespera-streaming-")) {
                wrongThreads.add(Thread.currentThread().getName());
            }
            Answer answer = answer(wireRequest);
            byte[] wire = answer.wire();
            int from = 4 + ByteBuffer.wrap(wire).getInt();
            header.accept(Arrays.copyOf(wire, from));
            // An in-memory body is one write without a hint; a stream is anything.
            Random random = new Random(answer.seed);
            while (from < wire.length) {
                int size = answer.isEventStream() ? 1 + random.nextInt(wire.length - from) : wire.length - from;
                byte[] chunk = Arrays.copyOfRange(wire, from, from + size);
                body.write(chunk, 0, size);
                Arrays.fill(chunk, (byte) '!'); // the native side reuses its array
                from += size;
                if (answer.isEventStream() && random.nextBoolean()) {
                    body.flush();
                }
            }
        }

        @Override
        public void close() {
            tokio.shutdownNow();
        }
    }

    /** The same exchange by an ordinary handler: Spring's request view, Spring's response, nothing of the bridge. */
    private static final class Reference implements WebHandler {
        @Override
        public Mono<Void> handle(ServerWebExchange exchange) {
            return DataBufferUtils.join(exchange.getRequest().getBody()).map(joined -> {
                byte[] body = new byte[joined.readableByteCount()];
                joined.read(body);
                DataBufferUtils.release(joined);
                return body;
            }).defaultIfEmpty(new byte[0]).flatMap(body -> write(exchange, body));
        }

        private static Map<String, String> endToEnd(ServerHttpRequest request) {
            Map<String, List<String>> all = new TreeMap<>();
            request.getHeaders().forEach((name, values) ->
                    all.putIfAbsent(name.toLowerCase(Locale.ROOT), List.copyOf(values)));
            for (String line : all.getOrDefault("connection", List.of())) {
                for (String token : line.split(",")) {
                    all.remove(token.trim().toLowerCase(Locale.ROOT));
                }
            }
            Map<String, String> fields = new TreeMap<>();
            all.forEach((name, values) -> {
                if (!HOP_BY_HOP.contains(name) && !name.equals("x-vespera-app")) {
                    fields.put(name, String.join(name.equals("cookie") ? "; " : ", ", values));
                }
            });
            return fields;
        }

        private static Mono<Void> write(ServerWebExchange exchange, byte[] received) {
            ServerHttpRequest request = exchange.getRequest();
            String method = request.getMethod().name();
            String path = request.getPath().value().replaceAll(";[^/]*", "");
            String query = request.getURI().getRawQuery();
            Answer answer = Answer.of(method, query == null || query.isEmpty() ? path : path + '?' + query,
                    endToEnd(request), received);
            ServerHttpResponse response = exchange.getResponse();
            response.setStatusCode(HttpStatusCode.valueOf(answer.status));
            response.getHeaders().add("content-type", answer.type);
            answer.fields.forEach(field -> response.getHeaders().add(field[0], field[1]));
            boolean head = method.equals("HEAD");
            byte[] body = answer.permitsBody() && !head ? answer.body : new byte[0];
            if (streams(request, method, answer)) {
                return response.writeAndFlushWith(body.length == 0 ? Flux.empty()
                        : Flux.just(Mono.just(response.bufferFactory().wrap(body))));
            }
            if (answer.permitsBody() && !(head && answer.body.length == 0 && answer.seed % 3 != 0)) {
                response.getHeaders().setContentLength(answer.body.length);
            }
            return body.length == 0 ? response.setComplete()
                    : response.writeWith(Mono.just(response.bufferFactory().wrap(body)));
        }

        /** A stream was asked for, or an event stream answers a bodyless GET that did not rule one out. */
        private static boolean streams(ServerHttpRequest request, String method, Answer answer) {
            int accept = ReactiveAccept.classify(request.getHeaders());
            if (method.equals("HEAD") || (accept & ReactiveAccept.STREAMING) != 0) {
                return !method.equals("HEAD");
            }
            return method.equals("GET") && answer.isEventStream() && (accept & ReactiveAccept.MAY_STREAM) != 0
                    && request.getHeaders().getContentLength() <= 0
                    && request.getHeaders().getFirst("transfer-encoding") == null;
        }
    }

    // ── Requests ─────────────────────────────────────────────────────────

    private static final List<String> PATHS = List.of("/a", "/", "/a/b;v=1/c", "/caf%C3%A9", "/a//b", "/%2F;x",
            "/users/42;jsessionid=AB", "/a.b~c!$'()*,");
    private static final List<String> ACCEPTS = List.of("", "Accept: */*\r\n", "Accept: application/json\r\n",
            "Accept: text/event-stream\r\n", "Accept: text/html,application/xhtml+xml,*/*;q=0.8\r\n",
            "Accept: application/json\r\naccept: application/x-ndjson;q=0.1\r\n", "Accept: text/event-stream;q=0\r\n");
    private static final List<String> FIELDS = List.of("X-A: 1\r\n", "x-a: 2\r\n", "X-A:\r\n", "Cookie: a=1\r\n",
            "cookie: b=2; c=3\r\n", "Connection: x-a\r\n", "Connection: Keep-Alive, X-B\r\n", "X-B: gone?\r\n",
            "Accept-Language: ko;q=0.9, en\r\n", "TE: trailers\r\n", "X-Latin: caf\u00e9\r\n",
            "X-Long-" + "n".repeat(70) + ": v\r\n", "Content-Type: application/json\r\n", "Keep-Alive: timeout=5\r\n",
            "Upgrade: h2c\r\n", "X-Vespera-App: _default\r\n", "Referer: http://x/\"q\"\r\n");

    private static String request(Random random, boolean alone) {
        String method = List.of("GET", "GET", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS")
                .get(random.nextInt(9));
        int status = List.of(200, 200, 200, 201, 204, 205, 206, 304, 400, 404, 500, 503).get(random.nextInt(12));
        int size = List.of(-1, -1, 0, 1, 17, 5_000, 70_000, 200_000).get(random.nextInt(8));
        String type = random.nextInt(3) == 0 ? "text/event-stream" : "application/json";
        StringBuilder request = new StringBuilder(method).append(' ').append(PATHS.get(random.nextInt(PATHS.size())))
                .append("?status=").append(status).append("&seed=").append(random.nextInt(10_000))
                .append(size < 0 ? "" : "&size=" + size).append("&type=").append(type)
                .append(random.nextInt(4) == 0 ? "&q=%20a+b?c" : "").append(" HTTP/1.1\r\nHost: x\r\n")
                .append(ACCEPTS.get(random.nextInt(ACCEPTS.size())));
        for (int i = random.nextInt(8); i > 0; i--) {
            request.append(FIELDS.get(random.nextInt(FIELDS.size())));
        }
        byte[] body = new byte[random.nextInt(4) == 0 ? 0 : random.nextInt(random.nextInt(8) == 0 ? 100_000 : 300)];
        for (int i = 0; i < body.length; i++) {
            body[i] = (byte) ('A' + random.nextInt(26));
        }
        String text = new String(body, StandardCharsets.US_ASCII);
        boolean bodies = !method.equals("GET") && !method.equals("HEAD") || random.nextInt(6) == 0;
        int framing = bodies ? random.nextInt(4) : 0;
        // Not without a body: the proxy never reads one of length 0, and reactor-netty closes a
        // connection whose Expect was not answered by a read.
        if (framing > 0 && body.length > 0 && alone && random.nextInt(4) == 0) {
            request.append("Expect: 100-continue\r\n");
        }
        switch (framing) {
            case 1, 2 -> request.append("Content-Length: ").append(body.length).append("\r\n\r\n").append(text);
            case 3 -> {
                request.append("Transfer-Encoding: chunked\r\n\r\n");
                for (int at = 0; at < body.length; ) {
                    int chunk = 1 + random.nextInt(body.length - at);
                    request.append(Integer.toHexString(chunk)).append("\r\n").append(text, at, at + chunk)
                            .append("\r\n");
                    at += chunk;
                }
                request.append("0\r\n\r\n");
            }
            default -> request.append("\r\n");
        }
        return request.toString();
    }

    private static List<Response> exchange(Connection client, List<String> pipelined) throws IOException {
        client.send(String.join("", pipelined));
        List<Response> responses = new ArrayList<>();
        for (String request : pipelined) {
            Response response;
            do {
                try {
                    response = client.read(request.startsWith("HEAD "));
                } catch (IOException unanswered) {
                    throw new IOException("no answer to request " + responses.size() + " of:\n"
                            + String.join("\n", pipelined.stream().map(ReactiveNettyOracleTest::start).toList()),
                            unanswered);
                }
            } while (response.status() == 100);
            responses.add(response);
        }
        return responses;
    }

    private static String comparable(Response response) {
        return response.statusLine() + '\n' + response.fields().stream()
                .map(field -> field.substring(0, field.indexOf(':')).toLowerCase(Locale.ROOT)
                        + field.substring(field.indexOf(':')))
                .sorted().toList() + '\n' + response.body();
    }

    private static String start(String text) {
        return text.substring(0, Math.min(600, text.length()));
    }

    /** {@code pollFirst}: the event loop asks Rust itself, which answers at once or later. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void theProxyAnswersLikeAnOrdinaryHandler(boolean pollFirst) throws Exception {
        Random random = new Random(20261224);
        int requests = 0;
        List<String> differences = new ArrayList<>();
        try (Rust rust = new Rust();
                VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(4, 64);
                ReactiveNettyFixture proxy = ReactiveNettyFixture.pipelined(new VesperaReactiveProxyHandler(
                        new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 0, null, List.of(),
                        CorsHandling.RUST, rust, Schedulers.parallel(), streaming, pollFirst));
                ReactiveNettyFixture plain = ReactiveNettyFixture.plain(new Reference())) {
            for (int connection = 0; connection < 40 && differences.size() < 6; connection++) {
                try (Connection viaProxy = proxy.connect(); Connection viaPlain = plain.connect()) {
                    boolean same = true;
                    for (int batch = 0; batch < 12 && same; batch++) {
                        List<String> pipelined = new ArrayList<>();
                        for (int i = random.nextInt(3) == 0 ? 1 + random.nextInt(4) : 1; i > 0; i--) {
                            pipelined.add(request(random, i == 1 && pipelined.isEmpty()));
                        }
                        requests += pipelined.size();
                        List<Response> expected = exchange(viaPlain, pipelined);
                        List<Response> actual = exchange(viaProxy, pipelined);
                        for (int i = 0; i < pipelined.size() && same; i++) {
                            String request = pipelined.get(i);
                            String handler = comparable(expected.get(i));
                            String proxied = comparable(actual.get(i));
                            same = handler.equals(proxied);
                            if (!same) {
                                differences.add(start(request) + "\n-- handler:\n" + start(handler)
                                        + "\n-- proxy:\n" + start(proxied));
                            }
                        }
                    }
                }
            }
            assertEquals("", String.join("\n====\n", differences));
            assertEquals(List.of(), List.copyOf(rust.wrongThreads), "blocking dispatches off the streaming pool");
        }
        assertTrue(requests > 500, "" + requests);
    }
}
