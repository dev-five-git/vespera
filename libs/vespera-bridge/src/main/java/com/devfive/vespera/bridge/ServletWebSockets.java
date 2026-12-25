package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.websocket.CloseReason;
import jakarta.websocket.DeploymentException;
import jakarta.websocket.Endpoint;
import jakarta.websocket.EndpointConfig;
import jakarta.websocket.Extension;
import jakarta.websocket.MessageHandler;
import jakarta.websocket.PongMessage;
import jakarta.websocket.RemoteEndpoint;
import jakarta.websocket.SendHandler;
import jakarta.websocket.SendResult;
import jakarta.websocket.Session;
import jakarta.websocket.server.ServerContainer;
import jakarta.websocket.server.ServerEndpointConfig;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import org.apache.tomcat.websocket.WsSession;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

/**
 * The WebSockets of the servlet proxy. The app answers the handshake like any request
 * ({@link WebSocketTunnel}); after a {@code 101} the server's own WebSocket support (Jakarta
 * WebSocket, a part of Boot's Tomcat starter) takes the connection over.
 *
 * <p>No thread waits for a client or for the app. While the app has much to read, Tomcat reads nothing
 * more from the client. The API has no way to ask another server for that: what the client sends then
 * is kept, up to the size of a request body ({@code vespera.bridge.max-buffered-request-bytes}).
 *
 * <p>An application need not have that support: only {@link Bridge} is linked against it, and only
 * {@link Tomcat} against Tomcat's. No signature outside of them shows a type of theirs.
 *
 * <p>Package-private: an internal collaborator of the proxy controller.
 */
final class ServletWebSockets {

    private static final Logger log = LoggerFactory.getLogger(ServletWebSockets.class);

    private final WebSocketOrigins origins;
    private final long maxAhead;
    private final WebSocketTunnel.Natives natives;
    /** Why there are none, once that is known. */
    private volatile String missing;

    /** @param maxAhead the bytes a client may be ahead of the app where it cannot be held up; 0 for any */
    ServletWebSockets(List<String> allowedOrigins, long maxAhead) {
        this(allowedOrigins, maxAhead, WebSocketTunnel.JNI);
    }

    /** Test seam: {@code natives} stands in for the native library. */
    ServletWebSockets(List<String> allowedOrigins, long maxAhead, WebSocketTunnel.Natives natives) {
        this.origins = new WebSocketOrigins(allowedOrigins);
        this.maxAhead = maxAhead <= 0 ? Long.MAX_VALUE : maxAhead;
        this.natives = natives;
    }

    /** Whether {@code request} is the handshake of a WebSocket, and there can be one. */
    boolean asked(HttpServletRequest request, RequestShape shape) {
        return missing == null && shape.definitelyBodyless
                && "websocket".equalsIgnoreCase(request.getHeader("Upgrade"))
                && "GET".equals(request.getMethod());
    }

    /**
     * Passes the handshake {@code wire} on to the app and writes its answer, or lets the server open
     * the WebSocket.
     *
     * @return {@code false} when nothing here can: the request goes the way of any other then
     */
    boolean serve(HttpServletRequest request, ProxyServletResponse response, ProxyExchange exchange, byte[] wire)
            throws IOException {
        Object server = request.getServletContext().getAttribute("jakarta.websocket.server.ServerContainer");
        if (server == null) {
            return without("the server has no WebSocket support (jakarta.websocket.server.ServerContainer)");
        }
        origins.check(request.getHeader("Origin"), request.getServerName(), request.getServerPort());
        WebSocketTunnel tunnel = new WebSocketTunnel(natives);
        byte[] answer;
        try {
            answer = tunnel.open(wire).join();
        } catch (UnsatisfiedLinkError withoutTheFeature) {
            return without("the native library was built without the feature `ws` of vespera");
        }
        exchange.mode = DispatchMode.SYNC;
        exchange.reachedRust = true;
        response.applyDefaultRequestId();
        boolean open = false;
        try {
            WireResponseWriter.writeWireResponse(answer, response, exchange.method);
            if (WebSocketTunnel.accepted(answer)) {
                Bridge.open(server, request, response, new Bridge(tunnel, maxAhead));
                // The server may have found something wrong with the handshake itself.
                open = response.getStatus() == HttpServletResponse.SC_SWITCHING_PROTOCOLS;
            }
        } finally {
            if (open) {
                tunnel.expectClient(WebSocketTunnel.HANDSHAKE_MILLIS);
            } else {
                tunnel.hangUp();
            }
        }
        return true;
    }

    private boolean without(String reason) {
        missing = reason;
        log.info("no WebSockets through this proxy: {}", reason);
        return false;
    }

    /**
     * What the API has no other way for than to wait: closing a session, and control frames. Each takes
     * a moment, or up to the server's timeout with a client that does not read.
     */
    private static final class Waiting {
        static final Executor THREADS = threads();

        private static Executor threads() {
            ThreadPoolExecutor threads = new ThreadPoolExecutor(64, 64, 10, TimeUnit.SECONDS,
                    new LinkedBlockingQueue<>(), task -> {
                        Thread thread = new Thread(task, "vespera-websocket");
                        thread.setDaemon(true);
                        return thread;
                    });
            threads.allowCoreThreadTimeOut(true);
            return threads;
        }
    }

    /** One WebSocket, between the session of the server and the tunnel to the app. Public for Jetty. */
    public static final class Bridge extends Endpoint implements WebSocketTunnel.Client {
        private final WebSocketTunnel tunnel;
        private final long maxAhead;
        /** The bytes received while the app had enough to read. */
        private final AtomicLong ahead = new AtomicLong();
        private Session session;
        private RemoteEndpoint.Async client;
        /** The app has said goodbye, or it is said for it. */
        private volatile boolean closing;

        private Bridge(WebSocketTunnel tunnel, long maxAhead) {
            this.tunnel = tunnel;
            this.maxAhead = maxAhead;
        }

        private static void open(Object server, HttpServletRequest request, HttpServletResponse response,
                Bridge bridge) throws IOException {
            ServerEndpointConfig config = ServerEndpointConfig.Builder.create(Bridge.class, "/")
                    .configurator(new Accepted(bridge, response.getHeader("Sec-WebSocket-Protocol")))
                    .build();
            try {
                ((ServerContainer) server).upgradeHttpToWebSocket(request, response, config, Map.of());
            } catch (DeploymentException failed) {
                throw new IllegalStateException(failed);
            }
        }

        @Override
        public void onOpen(Session opened, EndpointConfig config) {
            session = opened;
            client = opened.getAsyncRemote();
            // How long to wait for a client is up to the app.
            client.setSendTimeout(0);
            opened.addMessageHandler(String.class, (MessageHandler.Partial<String>) (part, last) ->
                    received(WebSocketTunnel.TEXT, last, ByteBuffer.wrap(part.getBytes(StandardCharsets.UTF_8))));
            opened.addMessageHandler(ByteBuffer.class, (MessageHandler.Partial<ByteBuffer>) (part, last) ->
                    received(WebSocketTunnel.BINARY, last, part));
            opened.addMessageHandler(PongMessage.class, (MessageHandler.Whole<PongMessage>) pong ->
                    received(WebSocketTunnel.PONG, true, pong.getApplicationData()));
            tunnel.connect(this);
        }

        private void received(int kind, boolean last, ByteBuffer payload) {
            int length = payload.remaining();
            byte[] bytes;
            if (payload.hasArray() && payload.arrayOffset() + payload.position() == 0) {
                bytes = payload.array();
            } else {
                bytes = new byte[length];
                payload.get(bytes);
            }
            if (!tunnel.received(kind, last, bytes, length) && !isTomcat() && ahead.addAndGet(length) > maxAhead) {
                closing = true;
                // What still comes goes nowhere.
                tunnel.hangUp();
                Waiting.THREADS.execute(() -> close(CloseReason.CloseCodes.TRY_AGAIN_LATER, ""));
            }
        }

        private boolean isTomcat() {
            return Tomcat.PRESENT && Tomcat.is(session);
        }

        @Override
        public void pause() {
            if (isTomcat()) {
                Tomcat.pause(session);
            }
        }

        @Override
        public void resume() {
            if (isTomcat()) {
                Tomcat.resume(session);
            }
            ahead.set(0);
        }

        @Override
        public void onClose(Session closed, CloseReason reason) {
            tunnel.hangUp(reason.getCloseCode().getCode(), reason.getReasonPhrase());
        }

        /** {@link #onClose} follows. */
        @Override
        public void onError(Session failed, Throwable failure) {
            log.debug("WebSocket {} failed", failed.getRequestURI(), failure);
        }

        @Override
        public boolean message(int kind, byte[] payload) {
            Sending sending = new Sending(tunnel);
            switch (kind) {
                case WebSocketTunnel.TEXT ->
                        client.sendText(new String(payload, StandardCharsets.UTF_8), sending);
                case WebSocketTunnel.BINARY -> client.sendBinary(ByteBuffer.wrap(payload), sending);
                case WebSocketTunnel.CLOSE -> {
                    closing = true;
                    int code = WebSocketTunnel.code(payload, CloseReason.CloseCodes.NORMAL_CLOSURE.getCode());
                    Waiting.THREADS.execute(() -> close(() -> code, WebSocketTunnel.reason(payload)));
                    return true;
                }
                default -> Waiting.THREADS.execute(() -> sending.ended(control(kind, payload)));
            }
            return sending.hasEnded();
        }

        private boolean control(int kind, byte[] payload) {
            try {
                if (kind == WebSocketTunnel.PING) {
                    client.sendPing(ByteBuffer.wrap(payload));
                } else {
                    client.sendPong(ByteBuffer.wrap(payload));
                }
                return true;
            } catch (IOException | RuntimeException gone) {
                return false;
            }
        }

        @Override
        public void closed() {
            if (!closing && session.isOpen()) {
                Waiting.THREADS.execute(() -> close(CloseReason.CloseCodes.UNEXPECTED_CONDITION, ""));
            }
        }

        /** {@link #onClose} is called within this, unless the session is closed already. */
        private void close(CloseReason.CloseCode code, String reason) {
            try {
                session.close(new CloseReason(code, reason));
            } catch (IOException | RuntimeException gone) {
                log.debug("WebSocket {} not closed in order", session.getRequestURI(), gone);
                tunnel.hangUp();
            }
        }
    }

    /** One message on its way to the client. */
    private static final class Sending extends AtomicBoolean implements SendHandler {
        private static final long serialVersionUID = 1L;

        private final transient WebSocketTunnel tunnel;

        Sending(WebSocketTunnel tunnel) {
            this.tunnel = tunnel;
        }

        @Override
        public void onResult(SendResult result) {
            ended(result.isOK());
        }

        void ended(boolean sent) {
            if (!sent) {
                tunnel.hangUp();
            }
            if (!compareAndSet(false, true)) {
                tunnel.resume();
            }
        }

        /** Whether it is sent already. If not, the app hears of it when it is. */
        boolean hasEnded() {
            return !compareAndSet(false, true);
        }
    }

    /** The handshake as the app has answered it. */
    private static final class Accepted extends ServerEndpointConfig.Configurator {
        private final Bridge bridge;
        private final String subprotocol;

        Accepted(Bridge bridge, String subprotocol) {
            this.bridge = bridge;
            this.subprotocol = subprotocol == null ? "" : subprotocol;
        }

        @Override
        public <T> T getEndpointInstance(Class<T> type) {
            return type.cast(bridge);
        }

        @Override
        public String getNegotiatedSubprotocol(List<String> supported, List<String> requested) {
            return subprotocol;
        }

        /** None, like the app on its own server: with compression a few bytes can become megabytes. */
        @Override
        public List<Extension> getNegotiatedExtensions(List<Extension> installed, List<Extension> requested) {
            return List.of();
        }

        /** {@link WebSocketOrigins} has checked it. */
        @Override
        public boolean checkOrigin(String origin) {
            return true;
        }
    }

    /** Tomcat can stop reading a session, which the API has no way for. */
    private static final class Tomcat {
        static final boolean PRESENT = present();

        private static boolean present() {
            try {
                return WsSession.class.getName() != null;
            } catch (LinkageError otherServer) {
                return false;
            }
        }

        static boolean is(Session session) {
            return session instanceof WsSession;
        }

        static void pause(Session session) {
            ((WsSession) session).suspend();
        }

        static void resume(Session session) {
            ((WsSession) session).resume();
        }
    }
}
