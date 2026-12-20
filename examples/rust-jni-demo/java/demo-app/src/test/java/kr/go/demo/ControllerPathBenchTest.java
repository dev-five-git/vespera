package kr.go.demo;

import com.sun.management.ThreadMXBean;
import java.lang.management.ManagementFactory;
import java.util.Arrays;
import java.util.Locale;
import java.util.function.Supplier;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.boot.test.context.SpringBootTest.WebEnvironment;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.mock.web.MockServletConfig;
import org.springframework.web.context.WebApplicationContext;
import org.springframework.web.servlet.DispatcherServlet;

/**
 * Controller-path benchmark: the whole Spring MVC request path of the proxy
 * ({@code DispatcherServlet.service()} → handler mapping → handler adapter →
 * {@code VesperaProxyController.proxy()} → JNI → real cdylib) per dispatch
 * mode, reporting ns/op and JVM bytes allocated per op on the calling thread
 * ({@code com.sun.management.ThreadMXBean#getThreadAllocatedBytes}).
 *
 * <p>Each op builds a fresh {@link MockHttpServletRequest} /
 * {@link MockHttpServletResponse} (a container allocates its request facade
 * too); the {@code harness} row is that cost alone, so a row's net
 * controller-path cost is its bytes/op minus the harness row. Allocation on
 * Tokio / producer threads (Rust side of streaming) is not on the calling
 * thread and is not counted.
 *
 * <p>Opt-in: {@code ./gradlew :demo-app:test --tests "*ControllerPathBench*" -Dvespera.bench=true}.
 * Lines start with {@code VESPERA_CTRL}.
 */
@EnabledIfSystemProperty(named = "vespera.bench", matches = "true")
@SpringBootTest(classes = VesperaHttpTestApplication.class, webEnvironment = WebEnvironment.MOCK,
        properties = {"vespera.bridge.exposed-apps=_default,admin",
                // application.yml turns DEBUG on for these: measure production levels.
                "logging.level.com.devfive.vespera.bridge=INFO",
                "logging.level.org.springframework.web.servlet=INFO",
                "logging.level.kr.go.demo=INFO"})
class ControllerPathBenchTest {

    @Autowired
    private WebApplicationContext context;

    private DispatcherServlet servlet;

    static {
        com.devfive.vespera.bridge.VesperaBridge.init("rust_jni_demo");
    }

    private static ThreadMXBean threadMx() {
        java.lang.management.ThreadMXBean base = ManagementFactory.getThreadMXBean();
        Assumptions.assumeTrue(base instanceof ThreadMXBean, "no com.sun.management.ThreadMXBean");
        ThreadMXBean tmx = (ThreadMXBean) base;
        if (!tmx.isThreadAllocatedMemoryEnabled()) {
            tmx.setThreadAllocatedMemoryEnabled(true);
        }
        return tmx;
    }

    private static byte[] body(int size) {
        byte[] bytes = new byte[size];
        Arrays.fill(bytes, (byte) 'x');
        return bytes;
    }

    private MockHttpServletRequest get(String path, String accept) {
        MockHttpServletRequest request = new BulkRequest(context, "GET", path);
        request.setProtocol("HTTP/1.1");
        request.addHeader("Accept", accept);
        return request;
    }

    private MockHttpServletRequest post(String path, byte[] content) {
        MockHttpServletRequest request = new BulkRequest(context, "POST", path);
        request.setProtocol("HTTP/1.1");
        request.addHeader("Accept", "application/json");
        request.setContentType("application/octet-stream");
        request.addHeader("Content-Length", Integer.toString(content.length));
        request.setContent(content);
        return request;
    }

    private void run(String name, int warmup, int measure, int expectStatus,
            Supplier<MockHttpServletRequest> requests, boolean dispatch) throws Exception {
        ThreadMXBean tmx = threadMx();
        long tid = Thread.currentThread().getId();
        for (int i = 0; i < warmup; i++) {
            once(requests, dispatch, expectStatus, name);
        }
        long allocBefore = tmx.getThreadAllocatedBytes(tid);
        long start = System.nanoTime();
        for (int i = 0; i < measure; i++) {
            once(requests, dispatch, expectStatus, name);
        }
        long elapsed = System.nanoTime() - start;
        long alloc = tmx.getThreadAllocatedBytes(tid) - allocBefore;
        System.out.println(String.format(Locale.ROOT, "VESPERA_CTRL mode=%-18s ns/op=%10.0f bytes/op=%10.0f",
                name, (double) elapsed / measure, (double) alloc / measure));
    }

    private void once(Supplier<MockHttpServletRequest> requests, boolean dispatch, int expectStatus,
            String name) throws Exception {
        MockHttpServletRequest request = requests.get();
        MockHttpServletResponse response = new DiscardingResponse();
        if (!dispatch) {
            return;
        }
        servlet.service(request, response);
        if (response.getStatus() != expectStatus) {
            throw new IllegalStateException(name + ": status " + response.getStatus() + " "
                    + response.getContentAsString());
        }
    }

    @Test
    void controllerPath() throws Exception {
        servlet = context.getBean(DispatcherServlet.class);
        servlet.init(new MockServletConfig(context.getServletContext(), "dispatcherServlet"));
        byte[] b2k = body(2 * 1024);
        byte[] b64k = body(64 * 1024);
        byte[] b256k = body(256 * 1024);
        byte[] b1m = body(1024 * 1024);

        run("harness", 5_000, 20_000, 200, () -> post("/echo", b2k), false);
        run("DIRECT GET /health", 10_000, 50_000, 200, () -> get("/health", "text/plain"), true);
        run("SYNC POST 2KiB", 5_000, 20_000, 200, () -> post("/echo", b2k), true);
        run("SYNC POST 64KiB", 2_000, 5_000, 200, () -> post("/echo", b64k), true);
        run("SYNC POST 256KiB", 500, 2_000, 200, () -> post("/echo", b256k), true);
        run("STREAMING SSE", 5_000, 20_000, 200, () -> get("/health", "text/event-stream"), true);
        run("BIDI POST 1MiB", 200, 500, 200, () -> post("/echo/stream", b1m), true);
        run("REJECT bad app", 5_000, 20_000, 404, () -> {
            MockHttpServletRequest request = get("/health", "text/plain");
            request.addHeader("X-Vespera-App", "nope");
            return request;
        }, true);
    }
}

/**
 * Request whose body stream reads in bulk ({@code MockHttpServletRequest}'s
 * delegating stream is fine, but keep the harness explicit and container-like).
 */
final class BulkRequest extends MockHttpServletRequest {
    private byte[] body = new byte[0];

    BulkRequest(WebApplicationContext context, String method, String path) {
        super(context.getServletContext(), method, path);
    }

    @Override
    public void setContent(byte[] content) {
        super.setContent(content);
        this.body = content;
    }

    @Override
    public jakarta.servlet.ServletInputStream getInputStream() {
        java.io.ByteArrayInputStream in = new java.io.ByteArrayInputStream(body);
        return new jakarta.servlet.ServletInputStream() {
            @Override public int read() { return in.read(); }
            @Override public int read(byte[] b, int off, int len) { return in.read(b, off, len); }
            @Override public boolean isFinished() { return in.available() == 0; }
            @Override public boolean isReady() { return true; }
            @Override public void setReadListener(jakarta.servlet.ReadListener listener) {
                throw new UnsupportedOperationException();
            }
        };
    }
}

/**
 * Response whose body stream discards bytes in bulk:
 * {@code MockHttpServletResponse} writes its stream byte by byte, which would
 * dominate the timing of large bodies.
 */
final class DiscardingResponse extends MockHttpServletResponse {
    private final jakarta.servlet.ServletOutputStream out = new jakarta.servlet.ServletOutputStream() {
        @Override public void write(int b) { }
        @Override public void write(byte[] b, int off, int len) { }
        @Override public boolean isReady() { return true; }
        @Override public void setWriteListener(jakarta.servlet.WriteListener listener) {
            throw new UnsupportedOperationException();
        }
    };

    @Override
    public jakarta.servlet.ServletOutputStream getOutputStream() {
        setCommitted(true);
        return out;
    }
}
