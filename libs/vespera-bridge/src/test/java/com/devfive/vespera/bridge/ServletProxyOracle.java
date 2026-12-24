package com.devfive.vespera.bridge;

import com.fasterxml.jackson.core.StreamReadFeature;
import com.fasterxml.jackson.databind.DeserializationFeature;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.json.JsonMapper;
import com.devfive.vespera.bridge.ServletProxyCorpus.Case;
import jakarta.servlet.Filter;
import jakarta.servlet.FilterChain;
import jakarta.servlet.ServletException;
import jakarta.servlet.ServletRequest;
import jakarta.servlet.ServletResponse;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.UncheckedIOException;
import java.net.URLDecoder;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Enumeration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Consumer;
import org.slf4j.MDC;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.SpringBootConfiguration;
import org.springframework.boot.autoconfigure.EnableAutoConfiguration;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.support.GenericApplicationContext;
import org.springframework.core.Ordered;

/**
 * Differential oracle of the servlet proxy: one real Spring Boot application on
 * an embedded Tomcat that answers every generated request
 * ({@link ServletProxyCorpus}) twice over a raw socket,
 *
 * <ul>
 *   <li>through the proxy ({@code x-side: prx}): the {@code DispatcherServlet},
 *       the autoconfigured mapping and handler adapter, the real
 *       {@link VesperaProxyController} in every dispatch mode, and only the JNI
 *       call replaced by a fake that records what Rust would receive and
 *       answers the scripted wire response;</li>
 *   <li>through a plain servlet filter ({@code x-side: ref}) that gives the same
 *       logical answer with nothing but the servlet API.</li>
 * </ul>
 *
 * <p>The two raw responses must be equal, what Rust received must match the
 * corpus' own model, and the connection must stay usable exactly when the
 * reference's does.
 */
final class ServletProxyOracle implements AutoCloseable {

    static final JsonMapper JSON = JsonMapper.builder()
            .enable(StreamReadFeature.STRICT_DUPLICATE_DETECTION)
            .enable(DeserializationFeature.FAIL_ON_TRAILING_TOKENS)
            .build();

    /** What the fake Rust side was handed for one dispatch. */
    static final class Seen {
        final DispatchMode via;
        final JsonNode header;
        volatile byte[] body;

        Seen(DispatchMode via, JsonNode header, byte[] body) {
            this.via = via;
            this.header = header;
            this.body = body;
        }
    }

    final Map<Integer, Case> cases = new ConcurrentHashMap<>();
    final Map<Integer, List<Seen>> seen = new ConcurrentHashMap<>();
    final Map<Integer, List<DispatchEvent>> events = new ConcurrentHashMap<>();
    /** Things that went wrong on a server thread (state left behind by a request). */
    final ConcurrentLinkedQueue<String> serverFindings = new ConcurrentLinkedQueue<>();
    private final Map<Long, Case> stash = new ConcurrentHashMap<>();
    private final AtomicLong tokens = new AtomicLong();
    private final ExecutorService tokio = Executors.newFixedThreadPool(2, task -> {
        Thread thread = new Thread(task, "oracle-tokio");
        thread.setDaemon(true);
        return thread;
    });
    private final boolean headerModes;
    private final ConfigurableApplicationContext context;
    private final ch.qos.logback.classic.Logger proxyLog;
    private final ch.qos.logback.classic.Level proxyLogLevel;
    final int port;

    /** @param headerModes the application's own resolver takes the mode from {@code x-mode} (else the built-in one runs) */
    ServletProxyOracle(boolean headerModes, String... properties) {
        this.headerModes = headerModes;
        SpringApplication app = new SpringApplication(App.class);
        app.addInitializers(ctx -> ((GenericApplicationContext) ctx)
                .registerBean(ServletProxyOracle.class, () -> this));
        List<String> args = new ArrayList<>(List.of("--server.port=0", "--server.tomcat.threads.max=2",
                "--server.tomcat.threads.min-spare=2", "--server.tomcat.max-keep-alive-requests=-1",
                "--spring.main.banner-mode=off", "--springdoc.api-docs.enabled=false",
                "--springdoc.swagger-ui.enabled=false"));
        args.addAll(List.of(properties));
        context = app.run(args.toArray(String[]::new));
        port = Integer.parseInt(context.getEnvironment().getProperty("local.server.port"));
        // Every scripted 5xx is one WARN line; put back in close() (other tests read these events).
        proxyLog = (ch.qos.logback.classic.Logger) org.slf4j.LoggerFactory.getLogger(VesperaProxyController.class);
        proxyLogLevel = proxyLog.getLevel();
        proxyLog.setLevel(ch.qos.logback.classic.Level.OFF);
    }

    @Override
    public void close() {
        context.close();
        tokio.shutdownNow();
        proxyLog.setLevel(proxyLogLevel);
    }

    <T> T bean(Class<T> type) {
        return context.getBean(type);
    }

    // ── The application ─────────────────────────────────────────────────

    @SpringBootConfiguration
    @EnableAutoConfiguration
    static class App {
        @Bean
        VesperaProxyController proxy(ServletProxyOracle oracle) {
            return oracle.controller();
        }

        @Bean
        FilterRegistrationBean<Filter> gate(ServletProxyOracle oracle) {
            return filter("gate", oracle::gate, Ordered.HIGHEST_PRECEDENCE);
        }

        @Bean
        FilterRegistrationBean<Filter> application(ServletProxyOracle oracle) {
            return filter("application", oracle::applicationFilter, Ordered.LOWEST_PRECEDENCE);
        }

        private static FilterRegistrationBean<Filter> filter(String name, Filter filter, int order) {
            FilterRegistrationBean<Filter> registration = new FilterRegistrationBean<>(filter);
            registration.setName(name);
            registration.setOrder(order);
            return registration;
        }
    }

    private VesperaProxyController controller() {
        DispatchModeResolver resolver = headerModes
                ? request -> DispatchMode.valueOf(request.getHeader("x-mode"))
                : new SmartDispatchModeResolver();
        DispatchObserver observer = event -> events.computeIfAbsent(
                event.requestId() == null ? 0 : event.requestId().hashCode(), k -> new CopyOnWriteArrayList<>())
                .add(event);
        return new VesperaProxyController(new HeaderAppNameResolver("X-Vespera-App", List.of("admin")), resolver,
                Executors.newFixedThreadPool(2, task -> {
                    Thread thread = new Thread(task, "oracle-async");
                    thread.setDaemon(true);
                    return thread;
                }),
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(observer), CorsHandling.RUST, new ServletPrincipalResolver(),
                direct(), natives(), true);
    }

    /** First filter: answers the reference side, and checks what a proxied request leaves on its thread. */
    private void gate(ServletRequest request, ServletResponse response, FilterChain chain)
            throws IOException, ServletException {
        HttpServletRequest http = (HttpServletRequest) request;
        String id = http.getHeader("x-case");
        if (id == null) {
            chain.doFilter(request, response);
            return;
        }
        Case c = cases.get(Integer.parseInt(id));
        if ("ref".equals(http.getHeader("x-side"))) {
            reference(c, http, (HttpServletResponse) response);
            return;
        }
        try {
            chain.doFilter(request, response);
        } finally {
            threadIsClean(c);
        }
    }

    private void threadIsClean(Case c) {
        if (MDC.get(VesperaProxyController.MDC_REQUEST_ID) != null) {
            serverFindings.add("request id left in the MDC by " + c.describe());
        }
        BridgeThreadState state = BridgeThreadState.peek();
        if (state != null && state.accumulator instanceof HeaderPolicy.ResponseHeaderAccumulator pooled) {
            for (int i = 0; i < pooled.names.length; i++) {
                if (pooled.names[i] != null || pooled.values[i] != null) {
                    serverFindings.add("response header " + pooled.names[i] + " left in the thread's pool by "
                            + c.describe());
                }
            }
        }
    }

    /** Last filter: what an application's own filter does to a request before the proxy runs. */
    private void applicationFilter(ServletRequest request, ServletResponse response, FilterChain chain)
            throws IOException, ServletException {
        HttpServletRequest http = (HttpServletRequest) request;
        HttpServletResponse out = (HttpServletResponse) response;
        String kind = http.getHeader("x-filter");
        switch (kind == null ? ServletProxyCorpus.Filter.NONE : ServletProxyCorpus.Filter.valueOf(kind)) {
            case READS_PARAMETERS -> http.getParameterMap();
            case WRAPS_REQUEST -> http = new AddedHeader(http);
            case WRAPS_RESPONSE -> out = new HttpServletResponseWrapper(out);
            case SETS_HEADERS -> filterHeaders(out);
            case NONE -> { }
        }
        chain.doFilter(http, out);
    }

    private static void filterHeaders(HttpServletResponse response) {
        response.setHeader("X-Frame-Options", "DENY");
        response.setHeader("Vary", "Accept");
        response.addHeader("Set-Cookie", "filter=1; Path=/");
        response.setHeader("Access-Control-Allow-Origin", "https://filter.example");
    }

    private static final class AddedHeader extends HttpServletRequestWrapper {
        private static final String NAME = "X-Added-By-Filter";

        AddedHeader(HttpServletRequest request) {
            super(request);
        }

        @Override
        public String getHeader(String name) {
            return NAME.equalsIgnoreCase(name) ? "yes" : super.getHeader(name);
        }

        @Override
        public Enumeration<String> getHeaders(String name) {
            return NAME.equalsIgnoreCase(name) ? Collections.enumeration(List.of("yes")) : super.getHeaders(name);
        }

        @Override
        public Enumeration<String> getHeaderNames() {
            List<String> names = new ArrayList<>(Collections.list(super.getHeaderNames()));
            names.add(NAME);
            return Collections.enumeration(names);
        }
    }

    // ── The reference: the same answer, given with the servlet API only ─

    private void reference(Case c, HttpServletRequest request, HttpServletResponse response) throws IOException {
        request.getInputStream().readAllBytes();
        if (c.filter == ServletProxyCorpus.Filter.SETS_HEADERS) {
            filterHeaders(response);
        }
        String id = ServletProxyCorpus.clientRequestId(c);
        response.setHeader("X-Request-Id", id != null ? id : "generated");
        if (ServletProxyCorpus.appIsHidden(c)) {
            plain(response, 404, VesperaProxyController.UNKNOWN_APP_MSG);
            return;
        }
        if (ServletProxyCorpus.parsedMultipart(c)
                && !(ServletProxyCorpus.foundConsumedByReading(c) && c.reads == ServletProxyCorpus.Reads.NOTHING)) {
            plain(response, 500, MultipartBodySupport.CONSUMED_MSG);
            return;
        }
        if (unreadableForm(c)) {
            plain(response, 400, FormBodySupport.UNREADABLE_PARAMETERS_MSG);
            return;
        }
        String failure = failureAnswer(c);
        if (failure != null) {
            plain(response, 500, failure);
            return;
        }
        response.setStatus(c.status);
        List<String> nominated = new ArrayList<>(List.of("connection", "keep-alive", "transfer-encoding", "content-length"));
        long declared = -1;
        for (String[] header : c.answerHeaders) {
            if (header[0].equals("connection")) {
                for (String token : header[1].split(",")) {
                    nominated.add(token.strip().toLowerCase(java.util.Locale.ROOT));
                }
            } else if (header[0].equals("content-length")) {
                declared = Long.parseLong(header[1]);
            }
        }
        List<String> replaced = new ArrayList<>(List.of("x-request-id", "access-control-allow-origin"));
        for (String[] header : c.answerHeaders) {
            if (nominated.contains(header[0])) {
                continue;
            }
            if (replaced.remove(header[0])) {
                // Rust's own request id and CORS answer win over the proxy's and a filter's.
                response.setHeader(header[0], header[1]);
            } else {
                response.addHeader(header[0], header[1]);
            }
        }
        boolean statusHasBody = ServletProxyCorpus.statusHasBody(c.status);
        boolean streamed = ServletProxyCorpus.streamed(c);
        if (c.failure == ServletProxyCorpus.Failure.LATE_STREAM_ERROR) {
            response.getOutputStream().write(c.answer, 0, SENT_BEFORE_FAILURE);
            response.getOutputStream().flush();
            throw new IOException("the body failed after its first bytes");
        }
        if (statusHasBody && c.head()) {
            if (declared >= 0) {
                response.setContentLengthLong(declared);
            }
        } else if (statusHasBody && !streamed) {
            response.setContentLengthLong(c.answer.length);
        }
        if (statusHasBody && !c.head() && c.answer.length > 0) {
            response.getOutputStream().write(c.answer);
        }
        if (streamed) {
            response.getOutputStream().flush();
        }
    }

    private static final int SENT_BEFORE_FAILURE = 150;

    /** The text of the proxy's own {@code 500} for a failed native call, or {@code null}. */
    private static String failureAnswer(Case c) {
        return switch (c.failure) {
            case THROWS -> ProxyErrors.GENERIC_FAILURE;
            case MALFORMED -> ServletProxyCorpus.streamed(c) ? ProxyErrors.STREAM_ABORTED : ProxyErrors.GENERIC_FAILURE;
            case STREAM_ERROR -> ProxyErrors.STREAM_ABORTED;
            case STREAM_PANIC -> ProxyErrors.RUST_PANIC;
            case NONE, LATE_STREAM_ERROR -> null;
        };
    }

    static void plain(HttpServletResponse response, int status, String text) throws IOException {
        byte[] body = text.getBytes(StandardCharsets.UTF_8);
        response.setStatus(status);
        response.setContentType("text/plain; charset=utf-8");
        response.setContentLength(body.length);
        response.getOutputStream().write(body);
        response.getOutputStream().flush();
    }

    /** Servlet 6.1: parameters that cannot be parsed throw. Tomcat 10.1 leaves them out. */
    private static final boolean STRICT_PARAMETERS =
            !org.apache.catalina.util.ServerInfo.getServerNumber().startsWith("10.");

    private static boolean unreadableForm(Case c) {
        return STRICT_PARAMETERS && ServletProxyCorpus.unreadableForm(c);
    }

    // ── The fake Rust side ──────────────────────────────────────────────

    /** Parses a request frame as strictly as Rust does and records it. */
    private Case receive(DispatchMode via, byte[] wire, byte[] streamedBody) {
        try {
            int headerLen = ByteBuffer.wrap(wire).getInt();
            JsonNode header = JSON.readTree(new String(wire, 4, headerLen, StandardCharsets.UTF_8));
            Case c = cases.get(Integer.parseInt(header.get("headers").get("x-case").asText()));
            byte[] body = streamedBody != null ? streamedBody : Arrays.copyOfRange(wire, 4 + headerLen, wire.length);
            seen.computeIfAbsent(c.id, k -> new CopyOnWriteArrayList<>()).add(new Seen(via, header, body));
            return c;
        } catch (IOException malformed) {
            serverFindings.add("Rust would refuse this frame: " + malformed);
            throw new UncheckedIOException(malformed);
        }
    }

    /** The complete wire answer of a buffered mode (or its scripted failure). */
    private static byte[] answer(Case c) {
        if (c.failure == ServletProxyCorpus.Failure.THROWS) {
            throw new IllegalStateException("scripted native failure");
        }
        return c.failure == ServletProxyCorpus.Failure.MALFORMED ? MALFORMED : ServletProxyCorpus.answerWire(c);
    }

    private static final byte[] MALFORMED = {0, 0, 0, 9, '{', '"', 's', 't', 'a', 't', 'u', 's', '"', ':'};

    private static final byte[] REJECTED_BODY = frame("{\"v\":1,\"status\":400,\"headers\":{\"x-rejected\":\"1\"}}");

    private static byte[] frame(String header) {
        byte[] json = header.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + json.length).putInt(json.length).put(json).array();
    }

    private static boolean eventStream(Case c) {
        return c.answerHeaders.stream().anyMatch(h -> h[0].equals("content-type") && h[1].startsWith("text/event-stream"));
    }

    private DirectModeDispatcher direct() {
        VesperaDirectBufferPool.DirectDispatcher dispatcher = (in, inLen, out) -> {
            byte[] request = new byte[inLen];
            in.get(0, request, 0, inLen);
            Case c = receive(DispatchMode.DIRECT, request, null);
            byte[] answer = answer(c);
            if (answer.length <= out.capacity() && !eventStream(c)) {
                out.put(0, answer);
                return answer.length;
            }
            // The overflow protocol of DirectStash: the finished answer stays in Rust under a token.
            long token = tokens.incrementAndGet();
            stash.put(token, c);
            out.putLong(0, token);
            out.put(8, (byte) (DirectStash.FLAG_EXACT | (eventStream(c) ? DirectStash.FLAG_STREAM : 0)));
            return -answer.length;
        };
        DirectStash.Ops ops = new DirectStash.Ops() {
            @Override
            public int fetch(long token, ByteBuffer out) {
                byte[] answer = ServletProxyCorpus.answerWire(stash.get(token));
                if (answer.length > out.capacity()) {
                    return -answer.length;
                }
                stash.remove(token);
                out.put(0, answer);
                return answer.length;
            }

            @Override
            public void stream(long token, Consumer<byte[]> header, OutputStream out) {
                try {
                    answerStream(stash.remove(token), header, out);
                } catch (IOException failure) {
                    throw new UncheckedIOException(failure);
                }
            }

            @Override
            public void discard(long token) {
                stash.remove(token);
            }
        };
        return new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                throw new IllegalStateException("the proxy passes its thread state");
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchProxyPooled(state, app, method, path, query, headers, body,
                        retry, virtual, natives()::syncDirect, dispatcher, ops, true);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body, boolean retry,
                    boolean virtual) {
                return VesperaDirectBufferPool.dispatchProxyPooled(state, app, method, path, query, headers, null,
                        body, retry, virtual, natives()::syncDirect, dispatcher, ops, true);
            }
        });
    }

    /** The header first, then the body in the scripted frames, with a flush hint now and then. */
    private static void answerStream(Case c, Consumer<byte[]> header, OutputStream out) throws IOException {
        if (c.failure == ServletProxyCorpus.Failure.THROWS) {
            throw new IllegalStateException("scripted native failure");
        }
        try {
            header.accept(c.failure == ServletProxyCorpus.Failure.MALFORMED
                    ? MALFORMED : ServletProxyCorpus.answerHead(c));
        } catch (RuntimeException callbackFailed) {
            // The native side clears it and aborts.
            throw new VesperaStreamAbortedException("vespera: response header callback failed before body streaming");
        }
        if (c.failure != ServletProxyCorpus.Failure.NONE) {
            out.write(c.answer, 0, Math.min(c.answer.length, SENT_BEFORE_FAILURE));
            if (c.failure == ServletProxyCorpus.Failure.LATE_STREAM_ERROR) {
                out.flush();
            }
            throw new VesperaStreamAbortedException(c.failure == ServletProxyCorpus.Failure.STREAM_PANIC
                    ? VesperaStreamAbortedException.PANIC_MESSAGE : "vespera: response body stream error");
        }
        int at = 0;
        for (int i = 0; i < c.frames.length; i++) {
            out.write(c.answer, at, c.frames[i]);
            at += c.frames[i];
            if (i % 5 == 1) {
                out.flush();
            }
        }
    }

    /** {@link ProxyNatives} plus the heap fallback of DIRECT. */
    private final class FakeNatives implements ProxyNatives {
        byte[] syncDirect(byte[] wire) {
            return answer(receive(DispatchMode.DIRECT, wire, null));
        }

        @Override
        public byte[] sync(byte[] wire, boolean virtual) {
            return answer(receive(DispatchMode.SYNC, wire, null));
        }

        @Override
        public CompletableFuture<byte[]> async(byte[] wire) {
            return CompletableFuture.supplyAsync(() -> answer(receive(DispatchMode.ASYNC, wire, null)), tokio);
        }

        @Override
        public void stream(byte[] wire, Consumer<byte[]> header, OutputStream body) throws IOException {
            answerStream(receive(DispatchMode.STREAMING, wire, null), header, body);
        }

        @Override
        public void streamBoth(byte[] wireHeader, Consumer<byte[]> header, InputStream request, OutputStream body)
                throws IOException {
            Case c = receive(DispatchMode.BIDIRECTIONAL_STREAMING, wireHeader, new byte[0]);
            List<Seen> all = seen.get(c.id);
            Seen mine = all.get(all.size() - 1);
            // As the JNI side does: the body is pulled by another thread.
            CompletableFuture<byte[]> producer = CompletableFuture.supplyAsync(() -> {
                try {
                    return switch (c.reads) {
                        case ALL -> request.readAllBytes();
                        case SOME -> request.readNBytes(c.body.length / 2);
                        case NOTHING -> new byte[0];
                    };
                } catch (IOException failure) {
                    throw new UncheckedIOException(failure);
                }
            }, tokio);
            try {
                mine.body = producer.join();
            } catch (CompletionException bodyFailed) {
                // An extractor that gets a failed body rejects the request.
                mine.body = null;
                header.accept(REJECTED_BODY);
                body.write("failed to read the request body".getBytes(StandardCharsets.US_ASCII));
                return;
            }
            answerStream(c, header, body);
            if (c.reads != ServletProxyCorpus.Reads.ALL) {
                request.close();
            }
        }
    }

    private FakeNatives natives() {
        return new FakeNatives();
    }

    // ── Comparison ──────────────────────────────────────────────────────

    /** Runs one case on both sides over {@code connections} and returns what differs (empty: nothing). */
    List<String> run(Case c, RawHttpConnection proxied, RawHttpConnection plain) {
        cases.put(c.id, c);
        List<String> found = new ArrayList<>();
        try {
            RawHttpConnection.Response reference = plain.exchange(ServletProxyCorpus.render(c, "ref"), c.head());
            RawHttpConnection.Response answer = proxied.exchange(ServletProxyCorpus.render(c, "prx"), c.head());
            compare(c, answer, reference, found);
            received(c, answer, proxied.localAddress(), found);
            if (answer.closes() && !proxied.atEnd() || reference.closes() && !plain.atEnd()) {
                found.add("announced close, connection stays open");
            }
        } catch (IOException | RuntimeException failure) {
            found.add("no valid exchange: " + failure);
        } finally {
            cases.remove(c.id);
            seen.remove(c.id);
        }
        for (String finding = serverFindings.poll(); finding != null; finding = serverFindings.poll()) {
            found.add(finding);
        }
        return found;
    }

    private static void compare(Case c, RawHttpConnection.Response answer, RawHttpConnection.Response reference,
            List<String> found) {
        if (answer.status() != reference.status()) {
            found.add("status " + answer.status() + " instead of " + reference.status() + " (" + answer.describe()
                    + " / " + reference.describe() + " / " + answer.text() + ')');
            return;
        }
        if (!answer.framing().equals(reference.framing())) {
            found.add("framing " + answer.framing() + " instead of " + reference.framing());
        }
        if (!Arrays.equals(body(c, answer), body(c, reference))) {
            found.add("body of " + answer.body().length + " bytes instead of " + reference.body().length);
        }
        if (answer.closes() != reference.closes()) {
            found.add("connection " + (answer.closes() ? "closed" : "kept") + ", reference "
                    + (reference.closes() ? "closed" : "kept"));
        }
        List<String> mine = fields(c, answer);
        List<String> theirs = fields(c, reference);
        if (c.failure != ServletProxyCorpus.Failure.NONE) {
            // A proxy error that replaces a Rust header puts the filters' headers back behind the request id.
            Collections.sort(mine);
            Collections.sort(theirs);
        }
        if (!mine.equals(theirs)) {
            found.add("headers " + mine + "\n   instead of " + theirs);
        }
    }

    /** The body; Tomcat adds Spring Boot's error page (it names the time) to one that failed half way. */
    private static byte[] body(Case c, RawHttpConnection.Response response) {
        if (c.failure != ServletProxyCorpus.Failure.LATE_STREAM_ERROR) {
            return response.body();
        }
        return new String(response.body(), StandardCharsets.ISO_8859_1)
                .replaceFirst("\"timestamp\":\"[^\"]*\"", "").getBytes(StandardCharsets.ISO_8859_1);
    }

    private static List<String> fields(Case c, RawHttpConnection.Response response) {
        List<String> fields = new ArrayList<>();
        for (String[] header : response.headers()) {
            String name = header[0].toLowerCase(java.util.Locale.ROOT);
            String value = header[1];
            // The container's clock may tick between the two answers; a date Rust gave is another one.
            if (name.equals("date") && c.answerHeaders.stream()
                    .noneMatch(h -> h[0].equals("date") && h[1].equals(header[1]))) {
                value = "<now>";
            } else if (name.equals("x-request-id") && (value.equals("generated")
                    || value.matches("[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"))) {
                value = "<generated>";
            }
            fields.add(name + ": " + value);
        }
        return fields;
    }

    /** What reached Rust against the corpus' model of it. */
    private void received(Case c, RawHttpConnection.Response answer, String client, List<String> found) {
        List<Seen> dispatches = seen.getOrDefault(c.id, List.of());
        if (ServletProxyCorpus.appIsHidden(c) || unreadableForm(c)
                || ServletProxyCorpus.parsedMultipart(c) && !ServletProxyCorpus.foundConsumedByReading(c)) {
            if (!dispatches.isEmpty()) {
                found.add("a refused request reached Rust");
            }
            return;
        }
        if (dispatches.size() != 1) {
            found.add(dispatches.size() + " dispatches instead of 1: " + answer.text());
            return;
        }
        Seen got = dispatches.get(0);
        JsonNode header = got.header;
        DispatchMode mode = ServletProxyCorpus.expectedMode(c);
        same("mode", mode, got.via, found);
        same("version", "1", header.get("v").asText(), found);
        same("method", c.method, header.get("method").asText(), found);
        same("path", ServletProxyCorpus.expectedPath(c) + (c.query().isEmpty() ? "" : "?" + c.query()),
                header.get("path").asText(), found);
        same("query", false, header.has("query"), found);
        same("app", ServletProxyCorpus.expectedApp(c),
                header.has("app") && !header.get("app").isNull() ? header.get("app").asText() : null, found);
        same("remote_addr", client, header.path("remote_addr").asText(null), found);
        same("scheme", "http", header.path("scheme").asText(null), found);
        same("principal", true, header.path("principal").isMissingNode() || header.path("principal").isNull(), found);
        Map<String, String> headers = new LinkedHashMap<>();
        header.get("headers").properties().forEach(e -> headers.put(e.getKey(), e.getValue().asText()));
        String requestId = headers.remove("x-request-id");
        String sentId = ServletProxyCorpus.clientRequestId(c);
        if (sentId != null ? !sentId.equals(requestId) : requestId == null || requestId.length() != 36) {
            found.add("request id " + requestId + " instead of " + sentId);
        }
        if (c.answerHeaders.stream().noneMatch(h -> h[0].equals("x-request-id"))) {
            same("echoed request id", requestId, answer.header("x-request-id"), found);
        }
        reported(c, requestId, mode, answer.status(), found);
        String length = headers.remove("content-length");
        same("headers", new java.util.TreeMap<>(ServletProxyCorpus.expectedHeaders(c, "prx")),
                new java.util.TreeMap<>(headers), found);
        if (ServletProxyCorpus.foundConsumedByReading(c)) {
            same("consumed body", c.reads == ServletProxyCorpus.Reads.NOTHING, got.body != null, found);
            return;
        }
        byte[] expected = c.reads == ServletProxyCorpus.Reads.ALL || mode != DispatchMode.BIDIRECTIONAL_STREAMING
                ? c.body
                : c.reads == ServletProxyCorpus.Reads.SOME ? Arrays.copyOf(c.body, c.body.length / 2) : new byte[0];
        if (ServletProxyCorpus.form(c) && !Arrays.equals(expected, got.body)) {
            // Rebuilt from the parameters (a filter consumed it): the same fields, grouped by name.
            same("form", formFields(expected), formFields(got.body), found);
            same("content-length", ServletProxyCorpus.expectedLength(c) == null ? null
                    : Integer.toString(got.body.length), length, found);
            return;
        }
        if (!Arrays.equals(expected, got.body)) {
            found.add("Rust got a body of " + got.body.length + " bytes instead of " + expected.length);
        }
        same("content-length", ServletProxyCorpus.expectedLength(c), length, found);
    }

    /** Exactly one {@link DispatchEvent} per request, naming what ran (it may arrive just after the response). */
    private void reported(Case c, String requestId, DispatchMode mode, int status, List<String> found) {
        int key = requestId == null ? 0 : requestId.hashCode();
        for (int i = 0; i < 400 && events.getOrDefault(key, List.of()).isEmpty(); i++) {
            try {
                Thread.sleep(5);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
        }
        List<DispatchEvent> reported = events.remove(key);
        if (reported == null || reported.size() != 1) {
            found.add("reported as " + reported + " instead of once");
            return;
        }
        DispatchEvent event = reported.get(0);
        same("reported mode", mode, event.mode(), found);
        same("reported status", status, event.status(), found);
        same("reported path", ServletProxyCorpus.expectedPath(c), event.path(), found);
        same("reported method", c.method, event.method(), found);
        same("reported panic", c.failure == ServletProxyCorpus.Failure.STREAM_PANIC, event.panicked(), found);
    }

    private static Map<String, List<String>> formFields(byte[] body) {
        Map<String, List<String>> fields = new LinkedHashMap<>();
        for (String pair : new String(body, StandardCharsets.US_ASCII).split("&")) {
            String[] parts = pair.split("=", 2);
            fields.computeIfAbsent(URLDecoder.decode(parts[0], StandardCharsets.UTF_8), k -> new ArrayList<>())
                    .add(parts.length > 1 ? URLDecoder.decode(parts[1], StandardCharsets.UTF_8) : "");
        }
        return fields;
    }

    private static void same(String what, Object expected, Object actual, List<String> found) {
        if (!java.util.Objects.equals(expected, actual)) {
            found.add(what + " " + actual + "\n   instead of " + expected);
        }
    }
}
