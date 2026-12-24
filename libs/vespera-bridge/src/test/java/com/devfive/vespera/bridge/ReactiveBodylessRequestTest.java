package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import java.io.BufferedInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.core.io.buffer.DefaultDataBufferFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpMethod;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.server.WebFilter;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.core.publisher.Flux;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;

/**
 * The servlet {@code RequestShape} rule on the WebFlux proxy: a safe HTTP/1.x
 * request with neither {@code Content-Length} nor {@code Transfer-Encoding}
 * (and any {@code Content-Length: 0} request) never subscribes to the request
 * body, while the connection stays reusable; a request that may carry a body
 * — including a length-less one on a protocol that frames bodies itself
 * (HTTP/2) or that cannot be identified — is still read. The same goes for an
 * unsafe request, as long as no filter put another request in its place.
 */
class ReactiveBodylessRequestTest {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    private final FakeTransport transport = new FakeTransport();
    /** Body subscriptions seen by the decorating filter. */
    private final AtomicInteger bodyReads = new AtomicInteger();
    private AnnotationConfigApplicationContext ctx;
    private DisposableServer server;

    @BeforeEach
    void start() {
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                null, List.of(), CorsHandling.RUST);
        ctx = new AnnotationConfigApplicationContext();
        ctx.register(WebFluxConfig.class);
        ctx.registerBean(VesperaReactiveHandlerMapping.class,
                () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
        ctx.registerBean("countBodyReads", WebFilter.class, () -> (exchange, chain) ->
                chain.filter(exchange.mutate().request(new ServerHttpRequestDecorator(exchange.getRequest()) {
                    @Override
                    public Flux<DataBuffer> getBody() {
                        return super.getBody().doOnSubscribe(subscription -> bodyReads.incrementAndGet());
                    }
                }).build()));
        ctx.refresh();
        ReactorHttpHandlerAdapter adapter =
                new ReactorHttpHandlerAdapter(WebHttpHandlerBuilder.applicationContext(ctx).build());
        server = HttpServer.create().host("127.0.0.1").port(0).handle(adapter).bindNow();
    }

    @AfterEach
    void stop() {
        server.disposeNow();
        ctx.close();
    }

    @Test
    void lengthlessSafeHttp11RequestsAreNotReadAndTheConnectionIsReused() throws Exception {
        try (Socket socket = new Socket(InetAddress.getLoopbackAddress(), server.port())) {
            socket.setSoTimeout((int) Duration.ofSeconds(10).toMillis());
            OutputStream out = socket.getOutputStream();
            InputStream in = new BufferedInputStream(socket.getInputStream());
            for (String method : List.of("GET", "OPTIONS", "GET", "HEAD")) {
                out.write((method + " /a HTTP/1.1\r\nHost: x\r\nAccept: application/json\r\n\r\n")
                        .getBytes(StandardCharsets.US_ASCII));
                out.flush();
                assertEquals(200, readResponse(in, method.equals("HEAD")));
            }
            out.write("POST /a HTTP/1.1\r\nHost: x\r\nAccept: application/json\r\nContent-Length: 0\r\n\r\n"
                    .getBytes(StandardCharsets.US_ASCII));
            out.flush();
            assertEquals(200, readResponse(in, false));
            assertEquals(0, bodyReads.get(), "no body subscription for a provably bodyless request");
            assertEquals("", transport.lastBody());

            // A GET that declares a body, and a POST with one, are read and forwarded.
            out.write("GET /a HTTP/1.1\r\nHost: x\r\nAccept: application/json\r\nContent-Length: 5\r\n\r\nhello"
                    .getBytes(StandardCharsets.US_ASCII));
            out.flush();
            assertEquals(200, readResponse(in, false));
            assertEquals("hello", transport.lastBody());
            out.write(("POST /a HTTP/1.1\r\nHost: x\r\nAccept: application/json\r\nTransfer-Encoding: chunked\r\n"
                    + "\r\n3\r\nabc\r\n0\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
            out.flush();
            assertEquals(200, readResponse(in, false));
            assertEquals("abc", transport.lastBody());
            assertEquals(2, bodyReads.get());
        }
        assertEquals(7, transport.requests.size(), "every request reached Rust on one connection");
    }

    /**
     * A length-less DELETE or POST has no body either (RFC 9112 6.3), but only as
     * the connection delivered it: a filter that replaces a body drops the length
     * of the original, so the headers of a request it put in place prove nothing.
     */
    @Test
    void aLengthlessUnsafeRequestIsBodylessOnlyAsItWasReceived() throws Exception {
        List<Boolean> bodyless = new CopyOnWriteArrayList<>();
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                null, List.of(), CorsHandling.RUST);
        try (ReactiveNettyFixture app = new ReactiveNettyFixture(handler, beans ->
                        beans.registerBean("replaceBody", WebFilter.class, () -> (exchange, chain) -> {
                            ServerHttpRequest request = exchange.getRequest();
                            if (request.getPath().value().equals("/replaced")) {
                                request = replaced(request);
                            }
                            bodyless.add(ReactiveFormBodySupport.definitelyBodyless(request,
                                    request.getMethod().name(), request.getHeaders().getContentLength()));
                            return chain.filter(exchange.mutate().request(request).build());
                        }));
                ReactiveNettyFixture.Connection client = app.connect()) {
            for (String method : List.of("DELETE", "POST", "PUT", "PATCH", "GET")) {
                assertEquals(200, client.exchange(method + " /a HTTP/1.1\r\nHost: x\r\n"
                        + "Accept: application/json\r\n\r\n").status());
                assertEquals("", transport.lastBody());
            }
            assertEquals(List.of(true, true, true, true, true), bodyless);
            bodyless.clear();
            for (String body : List.of("Content-Length: 3\r\n\r\nabc",
                    "Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n")) {
                assertEquals(200, client.exchange("DELETE /a HTTP/1.1\r\nHost: x\r\n" + body).status());
                assertEquals("abc", transport.lastBody());
            }
            assertEquals(200, client.exchange("POST /replaced HTTP/1.1\r\nHost: x\r\n"
                    + "Content-Length: 3\r\n\r\nabc").status());
            assertEquals("another body", transport.lastBody());
            assertEquals(List.of(false, false, false), bodyless);
            assertEquals(8, transport.requests.size());
        }
    }

    /** What a decompressing or decrypting filter does: another body, the length of the first one dropped. */
    private static ServerHttpRequest replaced(ServerHttpRequest request) {
        HttpHeaders headers = new HttpHeaders();
        request.getHeaders().forEach((name, values) -> {
            if (!name.equalsIgnoreCase(HttpHeaders.CONTENT_LENGTH)) {
                headers.addAll(name, values);
            }
        });
        return new ServerHttpRequestDecorator(request) {
            @Override
            public HttpHeaders getHeaders() {
                return headers;
            }

            @Override
            public Flux<DataBuffer> getBody() {
                return DataBufferUtils.join(super.getBody()).flatMapMany(received -> {
                    DataBufferUtils.release(received);
                    return Flux.just(DefaultDataBufferFactory.sharedInstance.wrap(
                            "another body".getBytes(StandardCharsets.US_ASCII)));
                });
            }
        };
    }

    @Test
    void unidentifiedProtocolKeepsReadingALengthlessBody() {
        // A non-reactor request (the protocol cannot be read): an HTTP/2 GET may carry DATA
        // frames without Content-Length, so it is read as before.
        MockServerHttpRequest request = MockServerHttpRequest.method(HttpMethod.GET, "/a").body("late");
        assertFalse(ReactiveFormBodySupport.definitelyBodyless(request, "GET", -1));
        assertTrue(ReactiveFormBodySupport.definitelyBodyless(request, "POST", 0));
        assertFalse(ReactiveFormBodySupport.definitelyBodyless(request, "POST", -1));
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                null, List.of(), CorsHandling.RUST);
        handler.handle(MockServerWebExchange.from(MockServerHttpRequest.method(HttpMethod.GET, "/a")
                .header("Accept", "application/json").body("late"))).block(Duration.ofSeconds(5));
        assertEquals("late", transport.lastBody());
    }

    /** Status of one HTTP/1.1 response (Content-Length or chunked body consumed). */
    private static int readResponse(InputStream in, boolean head) throws IOException {
        String status = line(in);
        long length = 0;
        boolean chunked = false;
        for (String header = line(in); !header.isEmpty(); header = line(in)) {
            String lower = header.toLowerCase(java.util.Locale.ROOT);
            if (lower.startsWith("content-length:")) {
                length = Long.parseLong(lower.substring(15).trim());
            } else if (lower.startsWith("transfer-encoding:") && lower.contains("chunked")) {
                chunked = true;
            }
        }
        if (!head) {
            if (chunked) {
                for (int size; (size = Integer.parseInt(line(in).trim(), 16)) > 0; line(in)) {
                    in.readNBytes(size);
                }
                line(in);
            } else {
                in.readNBytes((int) length);
            }
        }
        return Integer.parseInt(status.substring(9, 12));
    }

    private static String line(InputStream in) throws IOException {
        StringBuilder line = new StringBuilder();
        for (int c = in.read(); c != '\n'; c = in.read()) {
            if (c < 0) {
                throw new IOException("eof after " + line);
            }
            if (c != '\r') {
                line.append((char) c);
            }
        }
        return line.toString();
    }
}
