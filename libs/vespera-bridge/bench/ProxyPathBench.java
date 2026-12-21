package com.devfive.vespera.bridge;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;

import java.lang.management.ManagementFactory;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.NoSuchElementException;
import java.util.TreeMap;
import java.util.concurrent.TimeUnit;

import javax.management.MBeanServer;
import javax.management.ObjectName;

/**
 * Proxy-path micro-benchmark: the servlet proxy's own per-request work around
 * the native call, which {@code JniDispatchBench} (Map headers +
 * {@code decodeResponse}) does not exercise.
 *
 * <p>Each op mirrors one {@link VesperaProxyController} request: resolve the
 * request id, wrap the response in a {@link ProxyServletResponse}, build the
 * {@link ProxyHeaderSource} over a 12-header browser request
 * ({@code Connection: keep-alive}, {@code Accept}, cookies, ...), encode the
 * wire request, dispatch, apply the wire header through the real
 * {@link HeaderPolicy} accumulator into the response, and copy the body into a
 * no-op servlet stream.
 *
 * <ul>
 *   <li>{@code direct_get} / {@code direct_post_2k}: {@link DirectModeDispatcher}
 *       (pooled DIRECT) against the {@code rust-jni-demo} cdylib
 *       ({@code GET /headers}, {@code POST /echo} with a 2 KiB JSON body);</li>
 *   <li>{@code sync_post_2k}: the SYNC path (encode, {@code dispatchBytes},
 *       {@link WireResponseWriter#writeWireResponse});</li>
 *   <li>{@code pure_direct_get} / {@code pure_direct_post_2k}: the same DIRECT
 *       path with the native call replaced by a copy of a canned wire response
 *       into the pooled buffer, so it runs without the cdylib and its
 *       allocation count is exact ({@code -Dbench.pure=true} runs only these).</li>
 *   <li>{@code pure_direct_post_2k_array} / {@code pure_direct_post_2k_pooled}:
 *       {@code pure_direct_post_2k} including the request body read, which the
 *       modes above leave out (they are handed the body array): as the proxy
 *       read it before ({@code ProxyRequestBody.readBody} into a body-sized
 *       array, then copied into the pooled request buffer) and as it reads it
 *       now ({@link DirectRequestBody}: the servlet stream straight into the
 *       pooled buffer).</li>
 * </ul>
 *
 * <p>Reported per mode: median-block ns/op (round-robin blocks like
 * {@code JniDispatchBench}) and bytes/op from
 * {@code com.sun.management.ThreadMXBean#getThreadAllocatedBytes}. With
 * {@code -Dbench.histogram=true} under Epsilon GC
 * ({@code -XX:+UnlockExperimentalVMOptions -XX:+UseEpsilonGC -Xmx6g}) it also
 * prints objects/op per class of each pure mode (a class histogram diff over a
 * heap that never collects, so dead objects are counted).
 *
 * <p>Run (from {@code libs/vespera-bridge}, after {@code ./gradlew compileJava};
 * {@code CP} = {@code build/classes/java/main} + jakarta.servlet-api 6 +
 * spring-core / spring-jcl / spring-web 6.2 jars, {@code ;} on Windows):
 * <pre>
 *   javac -cp "$CP" -d build/proxy-bench bench/ProxyPathBench.java
 *   java -cp "build/proxy-bench:$CP" -Djava.library.path=../../target/release \
 *        com.devfive.vespera.bridge.ProxyPathBench
 *   java -cp "build/proxy-bench:$CP" -Dbench.pure=true com.devfive.vespera.bridge.ProxyPathBench
 * </pre>
 */
public final class ProxyPathBench {

    private ProxyPathBench() {}

    // ── fixtures ─────────────────────────────────────────────────────────

    private static final String[][] BROWSER_HEADERS = {
        {"Host", "api.example.com"},
        {"Connection", "keep-alive"},
        {"sec-ch-ua", "\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""},
        {"sec-ch-ua-mobile", "?0"},
        {"User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko)"
                + " Chrome/131.0.0.0 Safari/537.36"},
        {"Accept", "application/json, text/plain, */*"},
        {"sec-ch-ua-platform", "\"Windows\""},
        {"Sec-Fetch-Site", "same-origin"},
        {"Sec-Fetch-Mode", "cors"},
        {"Referer", "https://api.example.com/app/dashboard"},
        {"Accept-Encoding", "gzip, deflate, br, zstd"},
        {"Cookie", "SESSION=YzI1NmQ3ZjEtOGQ0Ny00ZTdiLWI2ZWEtM2Y3YzE4ZTk2YTQx; theme=dark; lang=ko"},
    };

    private static final byte[] JSON_2K = json2k();

    private static byte[] json2k() {
        StringBuilder sb = new StringBuilder(2048).append("{\"items\":[");
        int i = 0;
        while (sb.length() < 2000) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append("{\"id\":").append(i).append(",\"name\":\"item-").append(i).append("\",\"ok\":true}");
            i++;
        }
        sb.append("]}");
        while (sb.length() < 2048) {
            sb.insert(sb.length() - 1, ' ');
        }
        return sb.toString().getBytes(StandardCharsets.UTF_8);
    }

    private static String[][] postHeaders() {
        String[][] h = Arrays.copyOf(BROWSER_HEADERS, BROWSER_HEADERS.length + 2);
        h[BROWSER_HEADERS.length] = new String[] {"Content-Type", "application/json"};
        h[BROWSER_HEADERS.length + 1] = new String[] {"Content-Length", Integer.toString(JSON_2K.length)};
        return h;
    }

    /** A canned wire response: the header the Rust side emits plus {@code body}. */
    private static byte[] cannedWire(String headersJson, byte[] body) {
        String json = "{\"v\":1,\"status\":200,\"headers\":{" + headersJson
                + "},\"metadata\":{\"version\":\"0.6.0\"}}";
        byte[] header = json.getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocate(4 + header.length + body.length);
        wire.putInt(header.length).put(header).put(body);
        return wire.array();
    }

    private static final byte[] GET_BODY = ("[\"accept\",\"accept-encoding\",\"cookie\",\"host\",\"referer\","
            + "\"sec-ch-ua\",\"sec-ch-ua-mobile\",\"sec-ch-ua-platform\",\"sec-fetch-mode\","
            + "\"sec-fetch-site\",\"user-agent\",\"x-request-id\"]").getBytes(StandardCharsets.UTF_8);
    private static final byte[] CANNED_GET = cannedWire(
            "\"content-type\":\"application/json\",\"content-length\":\"" + GET_BODY.length + "\","
                    + "\"vary\":\"origin\",\"cache-control\":\"no-store\","
                    + "\"x-content-type-options\":\"nosniff\",\"x-trace-span\":\"7f3a9c1e2b4d\"",
            GET_BODY);
    private static final byte[] CANNED_POST = cannedWire(
            "\"content-type\":\"application/json\",\"x-content-type-options\":\"nosniff\","
                    + "\"content-length\":\"" + JSON_2K.length + "\"",
            JSON_2K);

    // ── servlet fakes (allocation-free per call) ──────────────────────────

    /** Reusable enumeration over a fixed array (reset per call, never nested with itself). */
    private static final class ArrayEnumeration implements Enumeration<String> {
        private String[] items = new String[0];
        private int next;
        private int end;

        ArrayEnumeration reset(String[] items, int from, int to) {
            this.items = items;
            this.next = from;
            this.end = to;
            return this;
        }

        @Override
        public boolean hasMoreElements() {
            return next < end;
        }

        @Override
        public String nextElement() {
            if (next >= end) {
                throw new NoSuchElementException();
            }
            return items[next++];
        }
    }

    private static final HttpServletRequest NO_REQUEST = (HttpServletRequest) java.lang.reflect.Proxy.newProxyInstance(
            ProxyPathBench.class.getClassLoader(), new Class<?>[] {HttpServletRequest.class},
            (proxy, method, args) -> {
                throw new UnsupportedOperationException(method.getName());
            });

    private static final HttpServletResponse NO_RESPONSE = (HttpServletResponse) java.lang.reflect.Proxy.newProxyInstance(
            ProxyPathBench.class.getClassLoader(), new Class<?>[] {HttpServletResponse.class},
            (proxy, method, args) -> {
                throw new UnsupportedOperationException(method.getName());
            });

    /** A request whose header lookups allocate nothing (Tomcat-like behaviour without its cost). */
    private static final class FakeRequest extends HttpServletRequestWrapper {
        private final String[] names;
        /** lower-case name -> single value array. */
        private final Map<String, String[]> values = new HashMap<>();
        private final ArrayEnumeration nameEnum = new ArrayEnumeration();
        private final ArrayEnumeration valueEnum = new ArrayEnumeration();
        private final ArrayEnumeration empty = new ArrayEnumeration();

        private String method = "GET";
        private byte[] body;
        private String contentType;
        private final FakeBody stream = new FakeBody();

        /** Give the request a body to read (rewound by {@link #getInputStream()}'s caller through {@link #rewind()}). */
        FakeRequest body(String method, String contentType, byte[] body) {
            this.method = method;
            this.contentType = contentType;
            this.body = body;
            stream.body = body;
            return this;
        }

        FakeRequest rewind() {
            stream.position = 0;
            return this;
        }

        @Override public String getMethod() { return method; }
        @Override public String getProtocol() { return "HTTP/1.1"; }
        @Override public long getContentLengthLong() { return body == null ? -1 : body.length; }
        @Override public String getContentType() { return contentType; }
        @Override public Object getAttribute(String name) { return null; }
        @Override public jakarta.servlet.ServletInputStream getInputStream() { return stream; }

        FakeRequest(String[][] headers) {
            super(NO_REQUEST);
            names = new String[headers.length];
            for (int i = 0; i < headers.length; i++) {
                names[i] = headers[i][0];
                String[] value = {headers[i][1]};
                values.put(headers[i][0], value);
                values.put(headers[i][0].toLowerCase(Locale.ROOT), value);
                // "Connection" is looked up by that literal spelling.
                values.put(capitalized(headers[i][0]), value);
            }
        }

        private static String capitalized(String name) {
            StringBuilder sb = new StringBuilder(name.toLowerCase(Locale.ROOT));
            for (int i = 0; i < sb.length(); i++) {
                if (i == 0 || sb.charAt(i - 1) == '-') {
                    sb.setCharAt(i, Character.toUpperCase(sb.charAt(i)));
                }
            }
            return sb.toString();
        }

        private String[] lookup(String name) {
            // Header names in the fixture: exact or lower-case spellings only
            // (what the proxy asks for), so no per-call lower-casing.
            String[] v = values.get(name);
            return v;
        }

        @Override
        public Enumeration<String> getHeaderNames() {
            return nameEnum.reset(names, 0, names.length);
        }

        @Override
        public Enumeration<String> getHeaders(String name) {
            String[] v = lookup(name);
            return v == null ? empty.reset(v, 0, 0) : valueEnum.reset(v, 0, v.length);
        }

        @Override
        public String getHeader(String name) {
            String[] v = lookup(name);
            return v == null ? null : v[0];
        }

        @Override
        public String getRemoteAddr() {
            return "203.0.113.7";
        }

        @Override
        public int getRemotePort() {
            return 51234;
        }

        @Override
        public String getScheme() {
            return "https";
        }

        @Override
        public boolean isSecure() {
            return true;
        }
    }

    private static final class NullServletOutputStream extends ServletOutputStream {
        long count;

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setWriteListener(WriteListener writeListener) {}

        @Override
        public void write(int b) {
            count++;
        }

        @Override
        public void write(byte[] b, int off, int len) {
            count += len;
        }

        /**
         * Servlet 6.1 {@code write(ByteBuffer)} (an override there, a plain
         * method on 6.0), consuming without copying like the byte[] overload:
         * the container's own copy happens on both paths, so the A/B with
         * {@code -Dvespera.direct.servletByteBufferWrite=false} measures the
         * DIRECT body scratch copy alone.
         */
        public void write(java.nio.ByteBuffer b) {
            count += b.remaining();
            b.position(b.limit());
        }
    }

    /** A servlet response that keeps nothing but the status (headers are dropped). */
    private static final class NoopResponse extends HttpServletResponseWrapper {
        final NullServletOutputStream out = new NullServletOutputStream();
        int status = 200;
        int headers;

        NoopResponse() {
            super(NO_RESPONSE);
        }

        void recycle() {
            status = 200;
            headers = 0;
        }

        @Override public void setStatus(int sc) { status = sc; }
        @Override public int getStatus() { return status; }
        @Override public void addHeader(String name, String value) { headers++; }
        @Override public void setHeader(String name, String value) { headers++; }
        @Override public boolean containsHeader(String name) { return false; }
        @Override public String getHeader(String name) { return null; }
        @Override public Collection<String> getHeaders(String name) { return Collections.emptyList(); }
        @Override public Collection<String> getHeaderNames() { return Collections.emptyList(); }
        @Override public void setContentLengthLong(long len) {}
        @Override public void setContentLength(int len) {}
        @Override public ServletOutputStream getOutputStream() { return out; }
        @Override public boolean isCommitted() { return false; }
        @Override public void reset() { recycle(); }
        @Override public void resetBuffer() {}
        @Override public void flushBuffer() {}
    }

    // ── ops ──────────────────────────────────────────────────────────────

    /** A container request stream over a fixed array ({@code read(byte[])} only, like Servlet 6.0). */
    private static final class FakeBody extends jakarta.servlet.ServletInputStream {
        byte[] body = new byte[0];
        int position;

        @Override
        public int read() {
            return position < body.length ? body[position++] & 0xFF : -1;
        }

        @Override
        public int read(byte[] target, int off, int len) {
            if (position >= body.length) {
                return -1;
            }
            int n = Math.min(len, body.length - position);
            System.arraycopy(body, position, target, off, n);
            position += n;
            return n;
        }

        @Override public boolean isFinished() { return position >= body.length; }
        @Override public boolean isReady() { return true; }
        @Override public void setReadListener(jakarta.servlet.ReadListener listener) { }
    }

    @FunctionalInterface
    private interface Op {
        int run() throws Exception;
    }

    private static final String APP_HEADER = "x-vespera-app";
    private static final String REQUEST_ID_HEADER = "x-request-id";

    private static Op directOp(DirectModeDispatcher dispatcher, FakeRequest request,
            String method, String path, byte[] body) {
        NoopResponse servlet = new NoopResponse();
        return () -> {
            servlet.recycle();
            String requestId = RequestIds.resolve(request.getHeader(REQUEST_ID_HEADER));
            ProxyServletResponse response = new ProxyServletResponse(servlet, REQUEST_ID_HEADER, requestId, null);
            response.applyDefaultRequestId();
            VesperaBridge.HeaderSource headers = new ProxyHeaderSource(
                    request, APP_HEADER, null, REQUEST_ID_HEADER, requestId, null);
            dispatcher.dispatch(response, null, method, path, null, headers, body, Boolean.FALSE, null);
            // As VesperaProxyController.proxy does when the request ends.
            response.returnWrittenStorage();
            return servlet.status;
        };
    }

    /**
     * {@link #directOp} including the request body read: {@code pooled} reads
     * the servlet stream straight into the pooled request buffer (what the
     * proxy does), else into a body-sized array first (what it did before).
     */
    private static Op directBodyOp(DirectModeDispatcher dispatcher, FakeRequest request,
            String method, String path, boolean pooled) {
        NoopResponse servlet = new NoopResponse();
        return () -> {
            servlet.recycle();
            request.rewind();
            String requestId = RequestIds.resolve(request.getHeader(REQUEST_ID_HEADER));
            ProxyServletResponse response = new ProxyServletResponse(servlet, REQUEST_ID_HEADER, requestId, null);
            response.applyDefaultRequestId();
            RequestShape shape = RequestShape.fresh(request);
            VesperaBridge.HeaderSource headers = new ProxyHeaderSource(
                    request, APP_HEADER, null, REQUEST_ID_HEADER, requestId, null);
            if (pooled) {
                dispatcher.dispatch(response, null, method, path, null, headers, null,
                        new DirectRequestBody(request, shape, 0, null), Boolean.FALSE, null);
            } else {
                byte[] body = ProxyRequestBody.readBody(request, shape, 0);
                dispatcher.dispatch(response, null, method, path, null, headers, body, Boolean.FALSE, null);
            }
            response.returnWrittenStorage();
            return servlet.status;
        };
    }

    private static Op syncOp(FakeRequest request, String method, String path, byte[] body) {
        NoopResponse servlet = new NoopResponse();
        return () -> {
            servlet.recycle();
            String requestId = RequestIds.resolve(request.getHeader(REQUEST_ID_HEADER));
            ProxyServletResponse response = new ProxyServletResponse(servlet, REQUEST_ID_HEADER, requestId, null);
            response.applyDefaultRequestId();
            VesperaBridge.HeaderSource headers = new ProxyHeaderSource(
                    request, APP_HEADER, null, REQUEST_ID_HEADER, requestId, null);
            byte[] wireReq = VesperaBridge.encodeRequest(null, method, path, null, headers, body);
            byte[] wireResp = VesperaBridge.dispatchBytes(wireReq);
            WireResponseWriter.writeWireResponse(wireResp, response, method);
            return servlet.status;
        };
    }

    /** DIRECT with the native call replaced by a copy of {@code canned} into the pooled out-buffer. */
    private static DirectModeDispatcher pureDispatcher(byte[] canned) {
        VesperaDirectBufferPool.DirectDispatcher fake = (in, inLen, out) -> {
            if (out.capacity() < canned.length) {
                return -canned.length;
            }
            out.put(0, canned, 0, canned.length);
            return canned.length;
        };
        return new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        app, method, path, query, headers, body, retry, fake);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path,
                    String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                    boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, fake);
            }
        });
    }

    // ── harness ──────────────────────────────────────────────────────────

    private static long longProp(String key, long def) {
        String v = System.getProperty(key);
        return v == null || v.isBlank() ? def : Long.parseLong(v.trim());
    }

    private static com.sun.management.ThreadMXBean threadMx() {
        com.sun.management.ThreadMXBean tmx =
                (com.sun.management.ThreadMXBean) ManagementFactory.getThreadMXBean();
        if (!tmx.isThreadAllocatedMemoryEnabled()) {
            tmx.setThreadAllocatedMemoryEnabled(true);
        }
        return tmx;
    }

    public static void main(String[] args) throws Exception {
        long warmupMillis = longProp("bench.warmupMillis", 2000);
        long blockMillis = longProp("bench.blockMillis", 20);
        int blocks = (int) longProp("bench.blocks", 40);
        int allocOps = (int) longProp("bench.allocOps", 200_000);
        boolean pureOnly = Boolean.getBoolean("bench.pure");

        FakeRequest get = new FakeRequest(BROWSER_HEADERS);
        FakeRequest post = new FakeRequest(postHeaders());
        List<String> names = new ArrayList<>();
        List<Op> ops = new ArrayList<>();
        names.add("pure_direct_get");
        ops.add(directOp(pureDispatcher(CANNED_GET), get, "GET", "/headers", null));
        names.add("pure_direct_post_2k");
        ops.add(directOp(pureDispatcher(CANNED_POST), post, "POST", "/echo", JSON_2K));
        FakeRequest postWithBody = new FakeRequest(postHeaders()).body("POST", "application/json", JSON_2K);
        names.add("pure_direct_post_2k_array");
        ops.add(directBodyOp(pureDispatcher(CANNED_POST), postWithBody, "POST", "/echo", false));
        names.add("pure_direct_post_2k_pooled");
        ops.add(directBodyOp(pureDispatcher(CANNED_POST), postWithBody, "POST", "/echo", true));
        if (!pureOnly) {
            VesperaBridge.init(System.getProperty("bench.library", "rust_jni_demo"));
            DirectModeDispatcher dispatcher = new DirectModeDispatcher(true);
            names.add("direct_get");
            ops.add(directOp(dispatcher, get, "GET", "/headers", null));
            names.add("direct_post_2k");
            ops.add(directOp(dispatcher, post, "POST", "/echo", JSON_2K));
            names.add("sync_post_2k");
            ops.add(syncOp(post, "POST", "/echo", JSON_2K));
        }

        int[] blockIters = new int[ops.size()];
        for (int m = 0; m < ops.size(); m++) {
            long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(warmupMillis);
            long iters = 0;
            long t0 = System.nanoTime();
            while (System.nanoTime() < deadline) {
                int status = ops.get(m).run();
                if (status != 200) {
                    System.err.println(names.get(m) + ": unexpected status " + status);
                    System.exit(1);
                }
                iters++;
            }
            double nsPerOp = (double) (System.nanoTime() - t0) / Math.max(1, iters);
            blockIters[m] = (int) Math.max(16, TimeUnit.MILLISECONDS.toNanos(blockMillis) / nsPerOp);
        }

        // bytes/op: deterministic, one long run per mode after warm-up.
        com.sun.management.ThreadMXBean tmx = threadMx();
        long tid = Thread.currentThread().getId();
        double[] bytesPerOp = new double[ops.size()];
        long sink = 0;
        for (int m = 0; m < ops.size(); m++) {
            Op op = ops.get(m);
            long before = tmx.getThreadAllocatedBytes(tid);
            for (int i = 0; i < allocOps; i++) {
                sink += op.run();
            }
            bytesPerOp[m] = (double) (tmx.getThreadAllocatedBytes(tid) - before) / allocOps;
        }

        long[][] blockNs = new long[ops.size()][blocks];
        for (int b = 0; b < blocks; b++) {
            for (int m = 0; m < ops.size(); m++) {
                Op op = ops.get(m);
                int n = blockIters[m];
                long t0 = System.nanoTime();
                for (int i = 0; i < n; i++) {
                    sink += op.run();
                }
                blockNs[m][b] = (System.nanoTime() - t0) / n;
            }
        }

        for (int m = 0; m < ops.size(); m++) {
            long[] sorted = blockNs[m].clone();
            Arrays.sort(sorted);
            System.out.printf(Locale.ROOT, "RESULT %-20s %7d ns/op %9.1f B/op%n",
                    names.get(m), sorted[blocks / 2], bytesPerOp[m]);
        }
        if (Boolean.getBoolean("bench.histogram")) {
            for (int m = 0; m < 2; m++) {
                histogram(names.get(m), ops.get(m), allocOps);
            }
        }
        System.out.println("retained_after_run_bytes " + VesperaDirectBufferPool.retainedBytesForBench());
        if (sink == 42) {
            System.out.println();
        }
        if (!pureOnly) {
            VesperaBridge.shutdown(java.time.Duration.ofSeconds(5));
        }
    }

    // ── objects/op (Epsilon GC class-histogram diff) ──────────────────────

    private static Map<String, long[]> classHistogram() throws Exception {
        MBeanServer server = ManagementFactory.getPlatformMBeanServer();
        String text = (String) server.invoke(new ObjectName("com.sun.management:type=DiagnosticCommand"),
                "gcClassHistogram", new Object[] {new String[] {"-all"}}, new String[] {String[].class.getName()});
        Map<String, long[]> counts = new HashMap<>();
        for (String line : text.split("\n")) {
            String[] parts = line.trim().split("\\s+");
            if (parts.length >= 4 && parts[0].endsWith(":")) {
                counts.put(parts[3], new long[] {Long.parseLong(parts[1]), Long.parseLong(parts[2])});
            }
        }
        return counts;
    }

    private static void histogram(String name, Op op, int n) throws Exception {
        Map<String, long[]> before = classHistogram();
        Map<String, long[]> noise = classHistogram();
        for (int i = 0; i < n; i++) {
            op.run();
        }
        Map<String, long[]> after = classHistogram();
        TreeMap<String, String> rows = new TreeMap<>();
        double total = 0;
        for (Map.Entry<String, long[]> e : after.entrySet()) {
            long[] b = noise.getOrDefault(e.getKey(), new long[2]);
            long[] b0 = before.getOrDefault(e.getKey(), new long[2]);
            long histogramNoise = b[0] - b0[0];
            double perOp = (double) (e.getValue()[0] - b[0] - histogramNoise) / n;
            if (perOp >= 0.01) {
                total += perOp;
                rows.put(e.getKey(), String.format(Locale.ROOT, "%6.2f", perOp));
            }
        }
        System.out.printf(Locale.ROOT, "OBJECTS %s %.2f objects/op%n", name, total);
        rows.forEach((cls, perOp) -> System.out.println("  " + perOp + "  " + cls));
    }
}
