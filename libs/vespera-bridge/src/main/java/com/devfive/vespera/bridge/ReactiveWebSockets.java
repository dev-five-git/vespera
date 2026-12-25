package com.devfive.vespera.bridge;

import java.util.List;
import org.reactivestreams.Subscription;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.web.reactive.socket.CloseStatus;
import org.springframework.web.reactive.socket.WebSocketHandler;
import org.springframework.web.reactive.socket.WebSocketMessage;
import org.springframework.web.reactive.socket.WebSocketSession;
import org.springframework.web.reactive.socket.server.WebSocketService;
import org.springframework.web.reactive.socket.server.support.HandshakeWebSocketService;
import org.springframework.web.reactive.socket.server.upgrade.ReactorNettyRequestUpgradeStrategy;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.publisher.BaseSubscriber;
import reactor.core.publisher.Flux;
import reactor.core.publisher.FluxSink;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;
import reactor.netty.http.server.WebsocketServerSpec;

/**
 * The WebSockets of the WebFlux proxy. The app answers the handshake like any request
 * ({@link WebSocketTunnel}); after a {@code 101} Spring's WebSocket support takes the connection over,
 * whatever server is under it. No thread waits for a client or for the app.
 *
 * <p>Unlike a servlet container, Spring puts a message of the client together before it hands it on: it
 * can be as long as the body of a request ({@code vespera.bridge.max-buffered-request-bytes}).
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveWebSockets {

    private static final Logger log = LoggerFactory.getLogger(ReactiveWebSockets.class);

    private final WebSocketOrigins origins;
    private final WebSocketTunnel.Natives natives;
    /** Why there are none, once that is known. */
    private volatile String missing;

    ReactiveWebSockets(List<String> allowedOrigins) {
        this(allowedOrigins, WebSocketTunnel.JNI);
    }

    /** Test seam: {@code natives} stands in for the native library. */
    ReactiveWebSockets(List<String> allowedOrigins, WebSocketTunnel.Natives natives) {
        this.origins = new WebSocketOrigins(allowedOrigins);
        this.natives = natives;
    }

    /**
     * The tunnel for {@code request}, or {@code null} when it is not the handshake of a WebSocket, or
     * there can be none.
     */
    WebSocketTunnel asked(ServerHttpRequest request, String method) {
        HttpHeaders headers = request.getHeaders();
        if (missing != null || !"GET".equals(method)
                || !"websocket".equalsIgnoreCase(headers.getFirst("upgrade"))) {
            return null;
        }
        origins.check(headers.getFirst("origin"), request.getURI().getHost(), request.getURI().getPort());
        return new WebSocketTunnel(natives);
    }

    /** From now on there are none. */
    void without(String reason) {
        missing = reason;
        log.info("no WebSockets through this proxy: {}", reason);
    }

    /**
     * Opens the WebSocket the app has accepted: finishes the handshake with what the response has by
     * now, which is complete then, and connects {@code tunnel}.
     *
     * @param longest the longest message of a client, in bytes
     * @param opened  runs when the handshake is complete
     */
    Mono<Void> open(ServerWebExchange exchange, WebSocketTunnel tunnel, int longest, Runnable opened) {
        String subprotocol = exchange.getResponse().getHeaders().getFirst("Sec-WebSocket-Protocol");
        boolean netty = ReactorNettyRequest.isNative(exchange.getRequest());
        WebSocketHandler handler = new WebSocketHandler() {
            @Override
            public List<String> getSubProtocols() {
                return subprotocol == null ? List.of() : List.of(subprotocol);
            }

            @Override
            public Mono<Void> handle(WebSocketSession session) {
                opened.run();
                return new Bridge(tunnel, session).run(netty);
            }
        };
        return Mono.defer(() -> {
            tunnel.expectClient(WebSocketTunnel.HANDSHAKE_MILLIS);
            return (netty ? Netty.service(longest) : new HandshakeWebSocketService())
                    .handleRequest(exchange, handler);
        }).doOnError(failed -> tunnel.hangUp()).doOnCancel(tunnel::hangUp);
    }

    /** The one class that is linked against reactor-netty, which an application need not have. */
    private static final class Netty {
        private Netty() {}

        /** For the server itself: what Spring would choose depends on all there is on the classpath. */
        static WebSocketService service(int longest) {
            return new HandshakeWebSocketService(new ReactorNettyRequestUpgradeStrategy(
                    () -> WebsocketServerSpec.builder().maxFramePayloadLength(longest)));
        }
    }

    /** One WebSocket, between the session of the server and the tunnel to the app. */
    private static final class Bridge extends BaseSubscriber<WebSocketMessage> implements WebSocketTunnel.Client {
        private final WebSocketTunnel tunnel;
        private final WebSocketSession session;
        /** Where the messages of the app go. */
        private FluxSink<WebSocketMessage> client;
        /** What the app has said goodbye with, or what is said for it. */
        private volatile CloseStatus goodbye;

        Bridge(WebSocketTunnel tunnel, WebSocketSession session) {
            this.tunnel = tunnel;
            this.session = session;
        }

        Mono<Void> run(boolean netty) {
            Flux<WebSocketMessage> messages = Flux.create(sink -> {
                client = sink;
                tunnel.connect(this);
                sink.onRequest(another -> tunnel.resume());
                session.receive().subscribe(this);
            });
            // reactor-netty asks for many messages at once, whatever their size, but takes as many streams
            // of messages as one likes. Another server takes one, and asks for one at a time. It may block
            // to send a control frame.
            Mono<Void> sent = netty
                    ? messages.concatMap(message -> session.send(Mono.just(message)), 1).then()
                    : session.send(messages.publishOn(Schedulers.boundedElastic(), 1));
            return sent.onErrorResume(this::lost)
                    .then(Mono.defer(() -> session.close(goodbye == null ? CloseStatus.SERVER_ERROR : goodbye)))
                    .onErrorResume(this::lost)
                    .doFinally(over -> hangUp(goodbye));
        }

        /** A client that is gone is not an error of the server. */
        private Mono<Void> lost(Throwable failure) {
            log.debug("WebSocket {} failed", session.getHandshakeInfo().getUri(), failure);
            tunnel.hangUp();
            return Mono.empty();
        }

        /** The client left with {@code status}, or without one. */
        private void hangUp(CloseStatus status) {
            if (status == null) {
                tunnel.hangUp();
            } else {
                tunnel.hangUp(status.getCode(), status.getReason());
            }
        }

        @Override
        protected void hookOnSubscribe(Subscription subscription) {
            request(1);
        }

        @Override
        protected void hookOnNext(WebSocketMessage message) {
            DataBuffer payload = message.getPayload();
            byte[] bytes = new byte[payload.readableByteCount()];
            payload.read(bytes);
            int kind = switch (message.getType()) {
                case TEXT -> WebSocketTunnel.TEXT;
                case BINARY -> WebSocketTunnel.BINARY;
                case PING -> WebSocketTunnel.PING;
                case PONG -> WebSocketTunnel.PONG;
            };
            if (tunnel.received(kind, true, bytes, bytes.length)) {
                request(1);
            }
        }

        @Override
        protected void hookOnComplete() {
            session.closeStatus().subscribe(this::hangUp, this::lost, tunnel::hangUp);
        }

        /** The client is gone, or it has sent a message that is too long. */
        @Override
        protected void hookOnError(Throwable failure) {
            lost(failure);
            goodbye = CloseStatus.TOO_BIG_TO_PROCESS;
            client.complete();
        }

        /** Nothing comes that was not asked for. */
        @Override
        public void pause() {}

        @Override
        public void resume() {
            request(1);
        }

        @Override
        public boolean message(int kind, byte[] payload) {
            if (kind == WebSocketTunnel.CLOSE) {
                goodbye = CloseStatus.create(WebSocketTunnel.code(payload, CloseStatus.NORMAL.getCode()),
                        WebSocketTunnel.reason(payload));
                client.complete();
                return true;
            }
            client.next(new WebSocketMessage(switch (kind) {
                case WebSocketTunnel.TEXT -> WebSocketMessage.Type.TEXT;
                case WebSocketTunnel.BINARY -> WebSocketMessage.Type.BINARY;
                case WebSocketTunnel.PING -> WebSocketMessage.Type.PING;
                default -> WebSocketMessage.Type.PONG;
            }, session.bufferFactory().wrap(payload)));
            return client.requestedFromDownstream() > 0;
        }

        @Override
        public void closed() {
            client.complete();
        }
    }
}
