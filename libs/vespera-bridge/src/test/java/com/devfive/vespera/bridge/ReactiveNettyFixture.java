package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import io.netty.buffer.UnpooledByteBufAllocator;
import io.netty.channel.Channel;
import io.netty.channel.ChannelOption;
import io.netty.channel.group.ChannelGroup;
import io.netty.channel.group.DefaultChannelGroup;
import io.netty.util.concurrent.GlobalEventExecutor;
import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.LockSupport;
import java.util.function.Consumer;
import java.util.function.UnaryOperator;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.web.reactive.HandlerMapping;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.reactive.handler.AbstractHandlerMapping;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebHandler;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.core.publisher.Mono;
import reactor.netty.ConnectionObserver;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;

/**
 * The reactive proxy in a WebFlux application on a real reactor-netty server,
 * spoken to over raw sockets: what a client gets byte for byte, including the
 * cases an HTTP client library hides (a connection closed without a response,
 * framing, keep-alive after an error, a malformed request).
 *
 * <p>The server's buffers come from an allocator that counts them:
 * {@link #close()} fails when one was not released.
 */
final class ReactiveNettyFixture implements AutoCloseable {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    /**
     * reactor-netty 1.2 (Spring Boot 3) stops reading a connection after a request that came in
     * before the exchange ahead of it had ended and was then answered at once: the request that
     * follows is never seen. Two things bring that about: a client that pipelines, whatever the
     * handler, and a response completed off the event loop, which the proxy never does. 1.4 has
     * fixed it.
     */
    private static final boolean STOPS_READING =
            HttpServer.class.getPackage().getImplementationVersion().startsWith("1.2.");

    /** How long a read waits before the response counts as missing. */
    static final int READ_TIMEOUT_MILLIS = 10_000;

    private final AnnotationConfigApplicationContext ctx = new AnnotationConfigApplicationContext();
    private final UnpooledByteBufAllocator buffers = new UnpooledByteBufAllocator(true);
    /** The connections that are not closed yet. */
    private final ChannelGroup connections = new DefaultChannelGroup(GlobalEventExecutor.INSTANCE);
    private final DisposableServer server;

    /** @param beans registers further beans (filters, mappings) before the context starts */
    ReactiveNettyFixture(VesperaReactiveProxyHandler handler, Consumer<AnnotationConfigApplicationContext> beans) {
        this(handler, beans, UnaryOperator.identity());
    }

    /** @param options what the server is to do differently (its threads, its protocols) */
    ReactiveNettyFixture(VesperaReactiveProxyHandler handler, Consumer<AnnotationConfigApplicationContext> beans,
            UnaryOperator<HttpServer> options) {
        this(beans.andThen(ctx -> registerProxy(ctx, handler)), options);
    }

    private static void registerProxy(AnnotationConfigApplicationContext ctx, VesperaReactiveProxyHandler handler) {
        ctx.registerBean(VesperaReactiveHandlerMapping.class,
                () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
    }

    /** The proxy alone, for clients that pipeline: the server reads on where it would stop. */
    static ReactiveNettyFixture pipelined(VesperaReactiveProxyHandler handler) {
        return new ReactiveNettyFixture(ctx -> registerProxy(ctx, handler), ReactiveNettyFixture::readingOn);
    }

    /** An application whose every path is served by {@code handler}, an ordinary WebFlux one; it reads on, too. */
    static ReactiveNettyFixture plain(WebHandler handler) {
        return new ReactiveNettyFixture(ctx -> ctx.registerBean("plain", HandlerMapping.class,
                () -> new AbstractHandlerMapping() {
                    @Override
                    protected Mono<?> getHandlerInternal(ServerWebExchange exchange) {
                        return Mono.just(handler);
                    }
                }), ReactiveNettyFixture::readingOn);
    }

    private static HttpServer readingOn(HttpServer http) {
        return STOPS_READING ? http.childObserve(ReactiveNettyFixture::readOn) : http;
    }

    private ReactiveNettyFixture(Consumer<AnnotationConfigApplicationContext> beans,
            UnaryOperator<HttpServer> options) {
        ctx.register(WebFluxConfig.class);
        beans.accept(ctx);
        ctx.refresh();
        HttpServer http = HttpServer.create().host("127.0.0.1").port(0)
                .childOption(ChannelOption.ALLOCATOR, buffers)
                .doOnConnection(connection -> connections.add(connection.channel()))
                .handle(new ReactorHttpHandlerAdapter(WebHttpHandlerBuilder.applicationContext(ctx).build()));
        server = options.apply(http).bindNow();
    }

    /** Asks for the next request after every exchange, which is what {@link #STOPS_READING} forgets. */
    private static void readOn(reactor.netty.Connection connection, ConnectionObserver.State state) {
        if (state == ConnectionObserver.State.DISCONNECTING) {
            Channel channel = connection.channel();
            channel.eventLoop().execute(channel::read);
        }
    }

    int port() {
        return server.port();
    }

    /** One connection, kept alive between requests. */
    Connection connect() throws IOException {
        return new Connection(new Socket(InetAddress.getLoopbackAddress(), server.port()));
    }

    /** Bytes of the server's buffers in use. */
    long bufferedBytes() {
        return buffers.metric().usedDirectMemory() + buffers.metric().usedHeapMemory();
    }

    @Override
    public void close() {
        server.disposeNow();
        ctx.close();
        // The last connections may still be closing, and each reads the end of its input into a
        // buffer: what counts is what is left once they are gone.
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        boolean closed = connections.isEmpty();
        long left = bufferedBytes();
        while (!(closed && left == 0) && System.nanoTime() < deadline) {
            LockSupport.parkNanos(TimeUnit.MILLISECONDS.toNanos(5));
            closed = connections.isEmpty();
            left = bufferedBytes();
        }
        assertEquals(0, left, "bytes of server buffers never released");
    }

    static final class Connection implements AutoCloseable {
        final Socket socket;
        private final InputStream in;

        private Connection(Socket socket) throws IOException {
            this.socket = socket;
            socket.setTcpNoDelay(true);
            socket.setSoTimeout(READ_TIMEOUT_MILLIS);
            in = new BufferedInputStream(socket.getInputStream());
        }

        /** Sends {@code request}, one byte per char. */
        void send(String request) throws IOException {
            socket.getOutputStream().write(request.getBytes(StandardCharsets.ISO_8859_1));
            socket.getOutputStream().flush();
        }

        /** Sends one request and reads its response; the method is taken from the request line. */
        Response exchange(String request) throws IOException {
            send(request);
            return read(request.startsWith("HEAD "));
        }

        /**
         * The next response (an interim {@code 1xx} one is returned on its own).
         *
         * @param head whether it answers a {@code HEAD} (no body whatever its fields say)
         * @throws EOFException when the server closed the connection instead
         */
        Response read(boolean head) throws IOException {
            Response bodyless = readHead();
            String statusLine = bodyless.statusLine();
            List<String> fields = bodyless.fields();
            int status = bodyless.status();
            if (head || status < 200 || status == 204 || status == 304) {
                return bodyless;
            }
            return new Response(statusLine, fields, body(bodyless));
        }

        /** The status line and fields of the next response, its body left unread. */
        Response readHead() throws IOException {
            String statusLine = line();
            List<String> fields = new ArrayList<>();
            for (String field = line(); !field.isEmpty(); field = line()) {
                fields.add(field);
            }
            return new Response(statusLine, fields, new byte[0]);
        }

        /** The next chunk of a chunked body; empty for the last one. */
        byte[] chunk() throws IOException {
            byte[] data = exactly(Integer.parseInt(line().trim(), 16));
            line();
            return data;
        }

        private byte[] body(Response headers) throws IOException {
            String coding = headers.field("transfer-encoding");
            if (coding != null && coding.toLowerCase(Locale.ROOT).contains("chunked")) {
                ByteArrayOutputStream body = new ByteArrayOutputStream();
                for (byte[] chunk = chunk(); chunk.length > 0; chunk = chunk()) {
                    body.write(chunk);
                }
                return body.toByteArray();
            }
            String length = headers.field("content-length");
            // Neither: the body ends with the connection.
            return length == null ? in.readAllBytes() : exactly(Integer.parseInt(length));
        }

        private byte[] exactly(int size) throws IOException {
            byte[] bytes = in.readNBytes(size);
            if (bytes.length < size) {
                throw new EOFException("the connection closed after " + bytes.length + " of " + size + " body bytes");
            }
            return bytes;
        }

        private String line() throws IOException {
            StringBuilder line = new StringBuilder();
            for (int c = in.read(); c != '\n'; c = in.read()) {
                if (c < 0) {
                    throw new EOFException("the server closed the connection after \"" + line + '"');
                }
                if (c != '\r') {
                    line.append((char) c);
                }
            }
            return line.toString();
        }

        /** Whether the server closed its side, with nothing more to read. */
        boolean closedByServer() throws IOException {
            return in.read() < 0;
        }

        @Override
        public void close() throws IOException {
            socket.close();
        }
    }

    /** One response: its field lines in wire order, its body without the transfer coding. */
    record Response(String statusLine, List<String> fields, byte[] bytes) {
        int status() {
            return Integer.parseInt(statusLine.substring(9, 12));
        }

        String body() {
            return new String(bytes, StandardCharsets.ISO_8859_1);
        }

        /** The first value of the field {@code lowerName}, or {@code null}. */
        String field(String lowerName) {
            for (String field : fields) {
                int colon = field.indexOf(':');
                if (field.substring(0, colon).toLowerCase(Locale.ROOT).equals(lowerName)) {
                    return field.substring(colon + 1).trim();
                }
            }
            return null;
        }
    }
}
