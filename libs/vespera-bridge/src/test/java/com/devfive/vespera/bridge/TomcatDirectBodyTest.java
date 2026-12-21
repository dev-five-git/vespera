package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.management.ThreadMXBean;
import jakarta.servlet.http.HttpServlet;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.lang.management.ManagementFactory;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.zip.GZIPInputStream;
import org.apache.catalina.Context;
import org.apache.catalina.connector.Connector;
import org.apache.catalina.startup.Tomcat;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/**
 * The DIRECT response body on a <em>real</em> embedded Tomcat with response
 * compression on ({@code server.compression.enabled=true}): the proxy's two
 * ways of writing a body larger than the response buffer.
 *
 * <ul>
 *   <li>handed to the container as a direct {@code ByteBuffer} (Servlet 6.1,
 *       the default without compression): Tomcat passes it to its output
 *       filters as direct slices, and {@code GzipOutputFilter} copies every
 *       slice without a backing array into a fresh {@code byte[]};</li>
 *   <li>copied through the proxy's per-thread 16 KiB scratch
 *       ({@code vespera.bridge.container-compression}, which follows
 *       {@code server.compression.enabled}): the filters get heap arrays.</li>
 * </ul>
 *
 * Both must deliver the same, correct, compressed response; the test also
 * measures what each allocates per response on the server's threads, which is
 * the reason the scratch path exists. The request goes through the real
 * {@link VesperaProxyController} entry point of the fast handler adapter, with
 * the native call replaced by a canned wire response.
 *
 * <p>The same server also checks the request side against the real container:
 * a {@code POST} body read straight into the pooled direct request buffer
 * ({@link DirectRequestBody}), through Tomcat's own
 * {@code read(ByteBuffer)} on Servlet 6.1.
 */
class TomcatDirectBodyTest {

    /** Larger than the pooled response floor and far larger than Tomcat's 8 KiB response buffer. */
    private static final byte[] LARGE = json(256 * 1024);
    /** Fits Tomcat's response buffer: goes to the container directly on both paths. */
    private static final byte[] SMALL = json(2 * 1024);

    private static Tomcat tomcat;
    private static Path baseDir;
    private static int port;
    private static final HttpClient CLIENT = HttpClient.newBuilder().version(HttpClient.Version.HTTP_1_1).build();

    private static byte[] json(int size) {
        StringBuilder sb = new StringBuilder(size + 64).append("{\"items\":[");
        for (int i = 0; sb.length() < size - 64; i++) {
            sb.append(i == 0 ? "" : ",").append("{\"id\":").append(i).append(",\"name\":\"item-").append(i * 7919L)
                    .append("\"}");
        }
        return sb.append("]}").toString().getBytes(StandardCharsets.UTF_8);
    }

    private static VesperaProxyController controller(byte[] body, boolean containerMayCompress) {
        byte[] wire = ServletProxyFakes.wire(
                "\"content-type\":\"application/json\",\"content-length\":\"" + body.length + "\"", body);
        VesperaProxyController controller = new VesperaProxyController(request -> null,
                new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(), null, null, ServletProxyFakes.cannedDirect(wire), true);
        controller.containerMayCompress(containerMayCompress);
        return controller;
    }

    /** Whether the container's request stream took the Servlet 6.1 buffer read ({@code null}: no POST yet). */
    private static volatile Boolean containerStreamTakesBuffers;

    /**
     * A controller whose native call answers with the SHA-256 of the request
     * body it was given (hex, as the response body): every byte the proxy read
     * from the container must have reached the wire request, in order.
     */
    private static VesperaProxyController digestingController() {
        VesperaDirectBufferPool.DirectDispatcher fake = (in, inLen, out) -> {
            byte[] wire = new byte[inLen];
            in.get(0, wire, 0, inLen);
            int headerLen = VesperaWireCodec.readHeaderLength(wire);
            byte[] hex;
            try {
                java.security.MessageDigest sha = java.security.MessageDigest.getInstance("SHA-256");
                sha.update(wire, 4 + headerLen, inLen - 4 - headerLen);
                hex = (java.util.HexFormat.of().formatHex(sha.digest()) + ":" + (inLen - 4 - headerLen))
                        .getBytes(StandardCharsets.US_ASCII);
            } catch (java.security.NoSuchAlgorithmException impossible) {
                throw new IllegalStateException(impossible);
            }
            byte[] response = ServletProxyFakes.wire(
                    "\"content-type\":\"text/plain\",\"content-length\":\"" + hex.length + "\"", hex);
            out.put(0, response, 0, response.length);
            return response.length;
        };
        DirectModeDispatcher direct = new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public java.nio.ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        BridgeThreadState.current(), app, method, path, query, headers, body, retry, fake);
            }

            @Override
            public java.nio.ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path,
                    String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                    boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, fake);
            }
        });
        return new VesperaProxyController(request -> null, new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(), null, null, direct, true);
    }

    private static void mount(Context context, String path, VesperaProxyController controller) {
        String name = "proxy" + path.replace('/', '-');
        Tomcat.addServlet(context, name, new HttpServlet() {
            private static final long serialVersionUID = 1L;

            @Override
            protected void service(HttpServletRequest request, HttpServletResponse response) throws IOException {
                if ("POST".equals(request.getMethod())) {
                    containerStreamTakesBuffers = ServletByteBufferRead.takes(request.getInputStream());
                }
                // What VesperaProxyHandlerAdapter does: the container's own response.
                controller.proxyContainerResponse(request, response);
            }
        });
        context.addServletMappingDecoded(path, name);
    }

    @BeforeAll
    static void start() throws Exception {
        baseDir = Files.createTempDirectory("vespera-tomcat-gzip-");
        tomcat = new Tomcat();
        tomcat.setBaseDir(baseDir.toString());
        Connector connector = new Connector("org.apache.coyote.http11.Http11NioProtocol");
        connector.setPort(0);
        // server.compression.enabled=true (Spring Boot's CompressionConnectorCustomizer sets these).
        connector.setProperty("compression", "on");
        connector.setProperty("compressionMinSize", "1024");
        connector.setProperty("compressibleMimeType", "application/json");
        tomcat.getService().addConnector(connector);
        tomcat.setConnector(connector);
        Context context = tomcat.addContext("", baseDir.toString());
        mount(context, "/direct-large", controller(LARGE, false));
        mount(context, "/scratch-large", controller(LARGE, true));
        mount(context, "/direct-small", controller(SMALL, false));
        mount(context, "/scratch-small", controller(SMALL, true));
        mount(context, "/digest", digestingController());
        tomcat.start();
        port = connector.getLocalPort();
    }

    @AfterAll
    static void stop() throws Exception {
        if (tomcat != null) {
            tomcat.stop();
            tomcat.destroy();
        }
        if (baseDir != null) {
            LoaderTestSupport.deleteTree(baseDir);
        }
    }

    private static HttpResponse<byte[]> get(String path, boolean gzip) throws Exception {
        HttpRequest.Builder request = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + path));
        if (gzip) {
            request.header("Accept-Encoding", "gzip");
        }
        return CLIENT.send(request.build(), HttpResponse.BodyHandlers.ofByteArray());
    }

    private static byte[] gunzip(byte[] compressed) throws IOException {
        try (GZIPInputStream in = new GZIPInputStream(new ByteArrayInputStream(compressed))) {
            return in.readAllBytes();
        }
    }

    /** Both write paths, both body sizes: the client gets the exact body, compressed by the container. */
    @Test
    void theCompressedResponseIsCorrectOnBothWritePaths() throws Exception {
        for (String path : new String[] {"/direct-large", "/scratch-large", "/direct-small", "/scratch-small"}) {
            byte[] expected = path.endsWith("large") ? LARGE : SMALL;
            // Twice: the second response comes from a thread whose pooled buffer has grown.
            for (int round = 0; round < 2; round++) {
                HttpResponse<byte[]> response = get(path, true);
                assertEquals(200, response.statusCode(), path);
                assertEquals("gzip", response.headers().firstValue("Content-Encoding").orElse(null), path);
                assertEquals("application/json", response.headers().firstValue("Content-Type").orElse(null), path);
                assertTrue(response.body().length < expected.length / 2, path + " compressed " + response.body().length);
                assertArrayEquals(expected, gunzip(response.body()), path);
                assertTrue(response.headers().firstValue("X-Request-Id").isPresent(), path);
            }
            // A client that does not accept gzip gets the body as it is, with its length.
            HttpResponse<byte[]> identity = get(path, false);
            assertEquals(200, identity.statusCode(), path);
            assertTrue(identity.headers().firstValue("Content-Encoding").isEmpty(), path);
            assertEquals(String.valueOf(expected.length),
                    identity.headers().firstValue("Content-Length").orElse(null), path);
            assertArrayEquals(expected, identity.body(), path);
        }
    }

    /**
     * A {@code POST} body against the real container: read straight into the
     * pooled direct request buffer (Tomcat 11: by its own
     * {@code read(ByteBuffer)}, in as many reads as the socket delivers; Tomcat
     * 10.1: through the scratch), for bodies below, at and far above the
     * container's read buffer, and one that makes the request buffer grow.
     */
    @Test
    void aPostBodyIsReadFromTheContainerStraightIntoThePooledBuffer() throws Exception {
        for (int length : new int[] {1, 2048, 8192, 8193, 70_000, 250_000}) {
            byte[] body = new byte[length];
            new java.util.Random(length).nextBytes(body);
            HttpResponse<String> response = CLIENT.send(
                    HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/digest"))
                            .header("Content-Type", "application/octet-stream")
                            .POST(HttpRequest.BodyPublishers.ofByteArray(body)).build(),
                    HttpResponse.BodyHandlers.ofString());
            assertEquals(200, response.statusCode(), "length " + length + ": " + response.body());
            String expected = java.util.HexFormat.of().formatHex(
                    java.security.MessageDigest.getInstance("SHA-256").digest(body)) + ":" + length;
            assertEquals(expected, response.body(), "length " + length);
        }
        assertEquals(ServletByteBufferRead.available(), containerStreamTakesBuffers,
                "Tomcat's request stream overrides read(ByteBuffer) exactly where Servlet 6.1 declares it");
    }

    /** A body the client cuts short is refused by the proxy; nothing reaches the handler. */
    @Test
    void aPostBodyCutShortIsNotDispatched() throws Exception {
        try (java.net.Socket socket = new java.net.Socket("127.0.0.1", port)) {
            socket.setSoTimeout(15_000);
            java.io.OutputStream out = socket.getOutputStream();
            out.write(("POST /digest HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/octet-stream\r\n"
                    + "Content-Length: 5000\r\nConnection: close\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
            out.write(new byte[1200]);
            out.flush();
            socket.shutdownOutput();
            String reply = new String(socket.getInputStream().readAllBytes(), StandardCharsets.ISO_8859_1);
            // The proxy's 400 (the body ended early), or the container's own
            // answer to the truncated request: never a 200 with a digest.
            assertTrue(reply.startsWith("HTTP/1.1 400") || reply.isEmpty() || reply.startsWith("HTTP/1.1 5"), reply);
            assertTrue(!reply.contains(":1200"), reply);
        }
    }

    /** Bytes the server's threads allocate per response of {@code path}. */
    private static long serverBytesPerResponse(String path) throws Exception {
        java.lang.management.ThreadMXBean base = ManagementFactory.getThreadMXBean();
        Assumptions.assumeTrue(base instanceof ThreadMXBean, "no com.sun.management.ThreadMXBean");
        ThreadMXBean threads = (ThreadMXBean) base;
        Assumptions.assumeTrue(threads.isThreadAllocatedMemorySupported());
        threads.setThreadAllocatedMemoryEnabled(true);
        for (int i = 0; i < 300; i++) {
            get(path, true);
        }
        long best = Long.MAX_VALUE;
        for (int round = 0; round < 3; round++) {
            long before = serverAllocated(threads);
            int requests = 100;
            for (int i = 0; i < requests; i++) {
                get(path, true);
            }
            best = Math.min(best, (serverAllocated(threads) - before) / requests);
        }
        return best;
    }

    private static long serverAllocated(ThreadMXBean threads) {
        long total = 0;
        for (Thread thread : Thread.getAllStackTraces().keySet()) {
            if (thread.getName().startsWith("http-nio-")) {
                long bytes = threads.getThreadAllocatedBytes(thread.getId());
                total += Math.max(0, bytes);
            }
        }
        return total;
    }

    /**
     * Why a compressing container gets the scratch copy: handed a direct
     * buffer, Tomcat's gzip filter allocates about the whole body per response;
     * through the scratch it allocates nothing that grows with the body.
     */
    @Test
    void theScratchPathSparesACompressingContainerTheBodySizedGarbage() throws Exception {
        long direct = serverBytesPerResponse("/direct-large");
        long scratch = serverBytesPerResponse("/scratch-large");
        long smallDirect = serverBytesPerResponse("/direct-small");
        long smallScratch = serverBytesPerResponse("/scratch-small");
        System.out.println("VESPERA_TOMCAT_GZIP servlet61=" + ServletByteBufferWrite.available()
                + " body=" + LARGE.length + " direct=" + direct + " scratch=" + scratch
                + " small(" + SMALL.length + ") direct=" + smallDirect + " scratch=" + smallScratch);
        assertTrue(scratch < LARGE.length / 4,
                "the scratch path must not allocate with the body: " + scratch + " bytes per response");
        if (ServletByteBufferWrite.available()) {
            assertTrue(direct > scratch + LARGE.length / 2, "the direct-buffer path is expected to cost about"
                    + " the body in garbage under compression (direct " + direct + ", scratch " + scratch
                    + "): if it no longer does, the container-compression scratch path has no reason left");
        }
        // A body that fits the response buffer goes to the container directly either way.
        assertTrue(Math.abs(smallDirect - smallScratch) < 4096, smallDirect + " vs " + smallScratch);
    }
}
