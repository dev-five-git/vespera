package kr.go.demo.reactive;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.VesperaBridge;
import com.devfive.vespera.bridge.VesperaReactiveProxyHandler;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.Principal;
import java.io.UncheckedIOException;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.TestConfiguration;
import org.springframework.context.ApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Import;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Mono;

/**
 * The WebFlux proxy end to end: a real reactor-netty server
 * ({@code RANDOM_PORT}), the autoconfigured
 * {@link VesperaReactiveProxyHandler}, and the real {@code rust_jni_demo}
 * cdylib — on a classpath with WebFlux but no servlet API / Spring MVC.
 */
@SpringBootTest(
        webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT,
        properties = "vespera.bridge.max-buffered-request-bytes=65536")
@Import(ReactiveProxyE2ETest.TrustedPrincipal.class)
class ReactiveProxyE2ETest {

    /**
     * Stands in for Spring Security WebFlux: authenticates
     * requests carrying {@code ?session=login} as {@code reactive-user} on the exchange
     * (server-side state, not a client header).
     */
    @TestConfiguration
    static class TrustedPrincipal {
        @Bean
        WebFilter authenticatePrincipalRoute() {
            Principal user = () -> "reactive-user";
            return (exchange, chain) -> "login".equals(exchange.getRequest().getQueryParams().getFirst("session"))
                    ? chain.filter(exchange.mutate().principal(Mono.just(user)).build())
                    : chain.filter(exchange);
        }
    }

    @Value("${local.server.port}")
    int port;

    @Autowired
    ApplicationContext context;

    /** Bounds every call: an HTTP timeout covers the response headers, so a hung CI run fails instead. */
    private static final Duration REQUEST_TIMEOUT = Duration.ofSeconds(30);

    private final HttpClient http = HttpClient.newBuilder().connectTimeout(Duration.ofSeconds(5)).build();

    private HttpResponse<String> get(String path, String... headers) throws Exception {
        HttpRequest.Builder request = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + path)).timeout(REQUEST_TIMEOUT);
        if (headers.length > 0) {
            request.headers(headers);
        }
        return http.send(request.build(), HttpResponse.BodyHandlers.ofString());
    }

    private long runs(String key) throws Exception {
        return Long.parseLong(get("/diag/runs/" + key).body());
    }

    private static void await(String what, ThrowingSupplier condition) throws Exception {
        long deadline = System.nanoTime() + Duration.ofSeconds(15).toNanos();
        while (System.nanoTime() < deadline) {
            if (condition.getAsBoolean()) {
                return;
            }
            Thread.sleep(20);
        }
        throw new AssertionError("timed out waiting for " + what);
    }

    @FunctionalInterface
    interface ThrowingSupplier {
        boolean getAsBoolean() throws Exception;
    }

    @Test
    void servletApiAndSpringMvcAreAbsent() {
        assertThrowsClassNotFound("jakarta.servlet.http.HttpServletRequest");
        assertThrowsClassNotFound("org.springframework.web.servlet.DispatcherServlet");
        assertTrue(VesperaBridge.isInitialized(), "vespera.bridge.library-name loaded the cdylib");
        assertEquals(1, context.getBeansOfType(VesperaReactiveProxyHandler.class).size());
    }

    private static void assertThrowsClassNotFound(String name) {
        try {
            Class.forName(name);
            throw new AssertionError(name + " must not be on the WebFlux demo classpath");
        } catch (ClassNotFoundException expected) {
            // ok
        }
    }

    @Test
    void proxiesBufferedRequestsToRust() throws Exception {
        // A concrete non-streaming Accept: a bodyless GET without one would
        // take the header-first (implicit streaming) path instead.
        HttpResponse<String> health = get("/health", "Accept", "application/json");
        assertEquals(200, health.statusCode());
        assertEquals("ok", health.body());
        assertTrue(health.headers().firstValue("x-request-id").isPresent());

        HttpResponse<String> echo = http.send(HttpRequest.newBuilder(
                        URI.create("http://127.0.0.1:" + port + "/echo")).timeout(REQUEST_TIMEOUT)
                .header("Content-Type", "application/json")
                .POST(HttpRequest.BodyPublishers.ofString("{\"hello\":\"webflux\"}")).build(),
                HttpResponse.BodyHandlers.ofString());
        assertEquals(200, echo.statusCode());
        assertEquals("{\"hello\":\"webflux\"}", echo.body());
        assertEquals("application/json", echo.headers().firstValue("content-type").orElseThrow());
    }

    /** {@code vespera.bridge.reactive-poll-first}, see {@link ReactivePollFirstE2ETest}. */
    boolean pollsFirst() {
        return false;
    }

    @Test
    void aReadyHandlerRunsOnAWorkerUnlessTheEventLoopPollsIt() throws Exception {
        for (int again = 0; again < 5; again++) {
            assertEquals(pollsFirst() ? "host" : "worker",
                    get("/diag/thread", "Accept", "application/json").body());
        }
    }

    /** {@link ReactiveStressProbe} in a JVM of its own: it shuts the runtime down. */
    @Test
    void cancelsDeadlinesAndAShutdownRaceWithReadyAndWaitingHandlers() throws Exception {
        List<String> command = new ArrayList<>(List.of(ProcessHandle.current().info().command().orElse("java"),
                "-cp", System.getProperty("java.class.path")));
        String nativeDir = System.getProperty("vespera.native.dir");
        if (nativeDir != null) {
            command.add("-Dvespera.native.dir=" + nativeDir);
        }
        // Few event loops, so that the clients keep each of them busy.
        command.add("-Dreactor.netty.ioWorkerCount=3");
        command.add(ReactiveStressProbe.class.getName());
        command.add(Boolean.toString(pollsFirst()));
        // A file, not a pipe, so that the bound below applies.
        Path log = Files.createTempFile("vespera-reactive-stress", ".log");
        try {
            Process child = new ProcessBuilder(command).redirectErrorStream(true).redirectOutput(log.toFile()).start();
            boolean exited = child.waitFor(120, TimeUnit.SECONDS);
            if (!exited) {
                child.destroyForcibly().waitFor(10, TimeUnit.SECONDS);
            }
            String text = Files.readString(log);
            assertTrue(exited, "still running:\n" + text);
            assertTrue(text.contains("RESULT ok "), text.substring(Math.max(0, text.length() - 6_000)));
        } finally {
            Files.deleteIfExists(log);
        }
    }

    @Test
    void aPanicOfAHandlerIsA500() throws Exception {
        HttpResponse<String> panicked = http.send(HttpRequest.newBuilder(
                        URI.create("http://127.0.0.1:" + port + "/echo/panic")).timeout(REQUEST_TIMEOUT)
                .POST(HttpRequest.BodyPublishers.noBody()).build(), HttpResponse.BodyHandlers.ofString());
        assertEquals(500, panicked.statusCode());
        assertEquals("ok", get("/health", "Accept", "application/json").body());
    }

    @Test
    void oversizedRequestBodyIs413() throws Exception {
        HttpResponse<String> response = http.send(HttpRequest.newBuilder(
                        URI.create("http://127.0.0.1:" + port + "/echo")).timeout(REQUEST_TIMEOUT)
                .POST(HttpRequest.BodyPublishers.ofString("x".repeat(70_000))).build(),
                HttpResponse.BodyHandlers.ofString());
        assertEquals(413, response.statusCode());
    }

    /**
     * The bridge's rule for an integer system property
     * ({@code VesperaNativeConfig.parseIntegerProperty}): an optional sign, then
     * {@code 0x} / {@code 0X} / {@code #} hexadecimal, else decimal. A leading zero
     * is decimal, unlike {@code Long.decode}, which reads {@code 01000000} as octal
     * and rejects {@code 0524288}. Malformed input throws NumberFormatException.
     *
     * <p>This is a copy kept for the E2E assertions; the source of truth is
     * {@code VesperaNativeConfigParseTest} in {@code libs/vespera-bridge}, which
     * pins the real {@code VesperaNativeConfig.parseIntegerProperty}. Keep the
     * two in step.
     */
    static long parseBridgeInteger(String text) {
        String sign = "";
        String digits = text;
        if (digits.startsWith("-") || digits.startsWith("+")) {
            sign = digits.substring(0, 1);
            digits = digits.substring(1);
        }
        int radix = 10;
        if (digits.startsWith("0x") || digits.startsWith("0X")) {
            radix = 16;
            digits = digits.substring(2);
        } else if (digits.startsWith("#")) {
            radix = 16;
            digits = digits.substring(1);
        }
        if (digits.startsWith("-") || digits.startsWith("+")) {
            throw new NumberFormatException("sign after the radix prefix: " + text);
        }
        return Long.parseLong(sign + digits, radix);
    }

    /**
     * 1 KiB chunks {@code /diag/panic-mid-body} must emit so at least one
     * coalesced batch is committed before the panic: at least one streaming
     * chunk's worth, at least 512 (the route stops at {@code MAX_DRIP_CHUNKS}
     * = 10 000 KiB, so a chunk above about 5 MiB is not matched by two).
     * The chunk size resolves like the bridge + Rust
     * (demo-app's {@code NonHeaderStreamingE2ETest} has the same helper):
     * the {@code vespera.streaming.chunkBytes} property (the bridge's decimal /
     * {@code 0x}-hex rule, see {@link #parseBridgeInteger}; malformed or
     * {@code <= 0} is never forwarded), else the
     * {@code VESPERA_STREAMING_CHUNK_BYTES} env var (unsigned 64-bit decimal,
     * else the default), else 256 KiB; clamped to 4 KiB .. 8 MiB.
     */
    static int panicChunksPastOneStreamingChunk(String property, String env) {
        long chunkBytes = 0;
        if (property != null) {
            try {
                chunkBytes = Math.min(Integer.MAX_VALUE, parseBridgeInteger(property.trim()));
            } catch (NumberFormatException malformed) {
                chunkBytes = 0;
            }
        }
        if (chunkBytes <= 0) {
            chunkBytes = 256 * 1024;
            if (env != null) {
                try {
                    // usize-like: unsigned 64-bit, clamped to the 8 MiB ceiling.
                    long value = Long.parseUnsignedLong(env.trim());
                    chunkBytes = Long.compareUnsigned(value, 8L * 1024 * 1024) > 0
                            ? 8L * 1024 * 1024 : value;
                } catch (NumberFormatException malformed) {
                    // Rust uses the default.
                }
            }
        }
        chunkBytes = Math.max(4 * 1024, Math.min(8L * 1024 * 1024, chunkBytes));
        return (int) Math.max(512, 2 * chunkBytes / 1024);
    }

    @Test
    void panicChunkSizingFollowsTheNativeChunkSizePrecedence() {
        assertEquals(512, panicChunksPastOneStreamingChunk(null, null));
        assertEquals(16384, panicChunksPastOneStreamingChunk(null, "8388608"));
        assertEquals(1024, panicChunksPastOneStreamingChunk("524288", "8388608"));
        assertEquals(2048, panicChunksPastOneStreamingChunk("0x100000", null));
        assertEquals(16384, panicChunksPastOneStreamingChunk("0", "8388608"));
        assertEquals(512, panicChunksPastOneStreamingChunk(null, "big"));
        // usize accepts up to 2^64-1 and clamps to 8 MiB; a value above Long.MAX_VALUE must
        // not fall back to the 256 KiB default (Rust gives 8 MiB here).
        assertEquals(16384, panicChunksPastOneStreamingChunk(null, "9223372036854775808"));
        assertEquals(16384, panicChunksPastOneStreamingChunk(null, "18446744073709551615"));
        assertEquals(512, panicChunksPastOneStreamingChunk(null, "-5"));
        // Leading zeros are decimal in the bridge, hex needs the 0x prefix.
        assertEquals(1953, panicChunksPastOneStreamingChunk("01000000", null));
        assertEquals(1024, panicChunksPastOneStreamingChunk("0524288", null));
        assertEquals(2048, panicChunksPastOneStreamingChunk("0x100000", null));
    }

    private HttpResponse<InputStream> streamPanic(int chunks) throws Exception {
        return http.send(HttpRequest.newBuilder(
                        URI.create("http://127.0.0.1:" + port + "/diag/panic-mid-body/" + chunks)).timeout(REQUEST_TIMEOUT)
                .header("Accept", "text/event-stream")
                .POST(HttpRequest.BodyPublishers.noBody()).build(),
                HttpResponse.BodyHandlers.ofInputStream());
    }

    /** A streamed body that panics before anything was committed: the proxy's 500, not Rust's 200. */
    @Test
    void streamedPanicBeforeTheCommitAnswersA500() throws Exception {
        HttpResponse<InputStream> response = streamPanic(0);
        assertEquals(500, response.statusCode());
        try (InputStream body = response.body()) {
            assertEquals("panic in Rust engine", new String(body.readAllBytes(), StandardCharsets.UTF_8));
        }
        assertEquals("text/plain; charset=utf-8", response.headers().firstValue("content-type").orElseThrow());
    }

    /** Once bytes reached the client the response cannot change: the transfer is cut short. */
    @Test
    void streamedPanicAfterTheCommitAbortsTheResponse() throws Exception {
        int chunks = panicChunksPastOneStreamingChunk(
                System.getProperty("vespera.streaming.chunkBytes"),
                System.getenv("VESPERA_STREAMING_CHUNK_BYTES"));
        HttpResponse<InputStream> response;
        try {
            response = streamPanic(chunks);
        } catch (IOException aborted) {
            // The body is past one streaming chunk, so the 200 was committed before
            // the panic: any abort before the status line is a different failure.
            throw new AssertionError("aborted before the 200 status line arrived", aborted);
        }
        assertEquals(200, response.statusCode());
        int received = 0;
        try (InputStream body = response.body()) {
            byte[] buffer = new byte[64 * 1024];
            for (int n; (n = body.read(buffer)) != -1; ) {
                received += n;
            }
        } catch (IOException aborted) {
            // The panic cuts the body short of its full length; a reset after the
            // whole body was delivered is not the case under test.
            assertTrue(received < chunks * 1024, "received " + received);
            return; // the connection was aborted mid-body
        }
        throw new AssertionError("a panicked stream completed cleanly after " + received + " bytes");
    }

    @Test
    void forwardsClientAddressPrincipalAndAppSelection() throws Exception {
        String client = get("/headers/client").body();
        assertTrue(client.startsWith("http 127.0.0.1:"), client);

        assertEquals("reactive-user [] ", get("/headers/principal?session=login").body());
        assertEquals(401, get("/headers/principal").statusCode(), "anonymous exchange: no principal forwarded");

        HttpResponse<String> admin = get("/dashboard", "X-Vespera-App", "admin");
        assertEquals(200, admin.statusCode(), admin.body());
        // Answered by the proxy's allowlist (exposed-apps: admin), not by
        // Rust: Rust's own unknown-app 404 names the app ("no app registered
        // with name '...'"); the proxy's never echoes it.
        HttpResponse<String> unexposed = get("/dashboard", "X-Vespera-App", "not-exposed");
        assertEquals(404, unexposed.statusCode());
        assertFalse(unexposed.body().contains("no app"), unexposed.body());
        assertFalse(unexposed.body().contains("not-exposed"), unexposed.body());

        String names = get("/headers", "X-Vespera-App", "_default", "X-Custom", "1").body();
        assertTrue(names.contains("x-custom"), names);
        assertFalse(names.contains("x-vespera-app"), "selection header never reaches Rust: " + names);
    }

    @Test
    void webFluxEndpointsWinOverTheCatchAll() throws Exception {
        assertEquals("hello from WebFlux", get("/java/hello").body());
    }

    @Test
    void eventStreamArrivesIncrementally() throws Exception {
        HttpResponse<InputStream> response = http.send(
                HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/stream/events")).timeout(REQUEST_TIMEOUT)
                        .header("Accept", "text/event-stream").build(),
                HttpResponse.BodyHandlers.ofInputStream());
        assertEquals(200, response.statusCode());
        assertEquals("text/event-stream", response.headers().firstValue("content-type").orElseThrow());
        // The stream itself is the resource: closing the BufferedReader would wait on the
        // reader lock held by a stalled readLine (see readLine), so close the body directly.
        try (InputStream body = response.body()) {
            Lines lines = new Lines(body,
                    new BufferedReader(new InputStreamReader(body, StandardCharsets.UTF_8)));
            assertEquals("data: event-0", readLine(lines));
            // Measured from the first event, not from the request: a cold runner may take
            // long to start the stream, but a buffered response would deliver all three
            // events together, while the handler spaces them 300 ms apart (~600 ms from event-0 to event-2).
            // The rest is what a busy runner may take to read the first.
            long firstEvent = System.nanoTime();
            assertEquals("", readLine(lines));
            assertEquals("data: event-1", readLine(lines));
            assertEquals("", readLine(lines));
            assertEquals("data: event-2", readLine(lines));
            long spreadMillis = Duration.ofNanos(System.nanoTime() - firstEvent).toMillis();
            assertTrue(spreadMillis >= 100, "events arrived together (" + spreadMillis + " ms apart)");
        }
    }

    // fetch() / curl send a wildcard Accept (*/*): an event stream must still arrive, not buffer forever.
    @Test
    void eventStreamWithAWildcardAcceptStillStreams() throws Exception {
        HttpResponse<InputStream> response = http.send(
                HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/stream/events")).timeout(REQUEST_TIMEOUT)
                        .header("Accept", "*/*").build(),
                HttpResponse.BodyHandlers.ofInputStream());
        assertEquals(200, response.statusCode());
        assertEquals("text/event-stream", response.headers().firstValue("content-type").orElseThrow());
        // The stream itself is the resource: closing the BufferedReader would wait on the
        // reader lock held by a stalled readLine (see readLine), so close the body directly.
        try (InputStream body = response.body()) {
            Lines lines = new Lines(body,
                    new BufferedReader(new InputStreamReader(body, StandardCharsets.UTF_8)));
            assertEquals("data: event-0", readLine(lines));
            // Same timing check as eventStreamArrivesIncrementally: a buffered response
            // would deliver all three events together (the handler spaces them 300 ms apart).
            long firstEvent = System.nanoTime();
            assertEquals("", readLine(lines));
            assertEquals("data: event-1", readLine(lines));
            assertEquals("", readLine(lines));
            assertEquals("data: event-2", readLine(lines));
            long spreadMillis = Duration.ofNanos(System.nanoTime() - firstEvent).toMillis();
            assertTrue(spreadMillis >= 100, "events arrived together (" + spreadMillis + " ms apart)");
        }

        // An ordinary response of such a GET is held back and keeps its Content-Length.
        HttpResponse<String> health = get("/health", "Accept", "*/*");
        assertEquals("ok", health.body());
        assertEquals("2", health.headers().firstValue("content-length").orElseThrow());
    }

    /** A streamed body and its line reader; the body is what a timed-out read closes. */
    private record Lines(InputStream body, BufferedReader reader) {
    }

    /**
     * The next line of a streamed body, bounded: the request timeout covers only the
     * response headers, so a stalled stream fails the test here instead of hanging.
     * The blocking read runs on a daemon thread owned by this call, not on the common
     * pool; on timeout the body is closed, which ends the stalled read, and the thread
     * is shut down either way.
     */
    private static String readLine(Lines lines) throws Exception {
        ExecutorService reader = Executors.newSingleThreadExecutor(task -> {
            Thread thread = new Thread(task, "sse-line-reader");
            thread.setDaemon(true);
            return thread;
        });
        try {
            return CompletableFuture.supplyAsync(() -> {
                try {
                    return lines.reader().readLine();
                } catch (IOException failure) {
                    throw new UncheckedIOException(failure);
                }
            }, reader).get(REQUEST_TIMEOUT.toSeconds(), TimeUnit.SECONDS);
        } catch (TimeoutException timeout) {
            lines.body().close();
            throw timeout;
        } finally {
            reader.shutdownNow();
        }
    }

    private static Socket rawGet(int port, String path, String... headerLines) throws IOException {
        Socket socket = new Socket(InetAddress.getLoopbackAddress(), port);
        socket.setSoTimeout((int) REQUEST_TIMEOUT.toMillis());
        StringBuilder request = new StringBuilder("GET " + path + " HTTP/1.1\r\nHost: localhost\r\n");
        for (String line : headerLines) {
            request.append(line).append("\r\n");
        }
        OutputStream out = socket.getOutputStream();
        out.write(request.append("\r\n").toString().getBytes(StandardCharsets.US_ASCII));
        out.flush();
        return socket;
    }

    @Test
    void clientDisconnectCancelsTheRustHandler() throws Exception {
        String key = "reactive-cancel-" + System.nanoTime();
        // A concrete non-streaming Accept keeps the cancellable buffered path (a
        // bodyless GET with `*/*` / no Accept is streamed header-first).
        try (Socket socket = rawGet(port, "/diag/sleep/" + key + "/30000", "Accept: application/json")) {
            await(key + " started", () -> runs(key + ":started") == 1);
        } // the client goes away mid-dispatch
        await(key + " dropped", () -> runs(key + ":dropped") == 1);
        assertEquals(0, runs(key), "the handler never ran to completion");
    }

    @Test
    void clientDisconnectStopsAStreamedResponse() throws Exception {
        String key = "reactive-drip-" + System.nanoTime();
        try (Socket socket = rawGet(port, "/diag/drip/" + key + "/10000/20", "Accept: text/event-stream")) {
            socket.setSoTimeout(10_000);
            byte[] head = socket.getInputStream().readNBytes(12);
            assertEquals("HTTP/1.1 200", new String(head, StandardCharsets.US_ASCII));
        }
        await(key + " dropped", () -> runs(key + ":dropped") == 1);
    }
}
