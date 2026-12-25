package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.websocket.CloseReason;
import jakarta.websocket.DeploymentException;
import jakarta.websocket.Endpoint;
import jakarta.websocket.MessageHandler;
import jakarta.websocket.RemoteEndpoint;
import jakarta.websocket.SendHandler;
import jakarta.websocket.SendResult;
import jakarta.websocket.Session;
import jakarta.websocket.server.ServerContainer;
import jakarta.websocket.server.ServerEndpointConfig;
import java.io.IOException;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Proxy;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * The servlet side against the API alone: a server that is not Tomcat (its session cannot be told to
 * stop reading), and what a server may refuse.
 */
class ServletWebSocketsOtherServerTest {

    private final FakeWebSocketApp app = new FakeWebSocketApp();
    private final ServletWebSockets webSockets = new ServletWebSockets(List.of(), app);
    private final MockHttpServletRequest request = new MockHttpServletRequest("GET", "/chat");
    private final MockHttpServletResponse response = new MockHttpServletResponse();
    /** What becomes of the session. */
    private final BlockingQueue<String> session = new LinkedBlockingQueue<>();
    private final Map<Class<?>, MessageHandler> handlers = new HashMap<>();
    /** The last message, on its way until this is told. */
    private volatile SendHandler sending;
    private volatile Exception failure;
    private Endpoint endpoint;

    @SuppressWarnings("unchecked")
    private static <T> T stub(Class<T> type, InvocationHandler calls) {
        return (T) Proxy.newProxyInstance(type.getClassLoader(), new Class<?>[] {type}, calls);
    }

    private final RemoteEndpoint.Async client = stub(RemoteEndpoint.Async.class, (self, method, args) -> {
        if (method.getName().equals("setSendTimeout")) {
            return null;
        }
        if (failure != null) {
            throw failure;
        }
        session.add(method.getName());
        if (args.length == 2) {
            sending = (SendHandler) args[1];
        }
        return null;
    });

    private final Session opened = stub(Session.class, (self, method, args) -> switch (method.getName()) {
        case "getAsyncRemote" -> client;
        case "isOpen" -> true;
        case "getRequestURI" -> URI.create("/chat");
        case "addMessageHandler" -> handlers.put((Class<?>) args[0], (MessageHandler) args[1]);
        case "close" -> {
            CloseReason reason = (CloseReason) args[0];
            session.add("close " + reason.getCloseCode().getCode());
            if (failure != null) {
                throw failure;
            }
            yield null;
        }
        default -> throw new UnsupportedOperationException(method.getName());
    });

    private void serve(ServerContainer server) throws IOException {
        request.getServletContext().setAttribute("jakarta.websocket.server.ServerContainer", server);
        ProxyExchange exchange = new ProxyExchange(null, List.of(), "GET", null);
        assertTrue(webSockets.serve(request, new ProxyServletResponse(response, null, null),
                exchange, "\0\0\0\2{}".getBytes(StandardCharsets.UTF_8)));
    }

    private void connect() throws IOException {
        serve(stub(ServerContainer.class, (self, method, args) -> {
            ServerEndpointConfig config = (ServerEndpointConfig) args[2];
            assertTrue(config.getConfigurator().checkOrigin("null"));
            assertEquals(List.of(), config.getConfigurator().getNegotiatedExtensions(List.of(), List.of()));
            endpoint = config.getConfigurator().getEndpointInstance(Endpoint.class);
            response.setStatus(101);
            return null;
        }));
        endpoint.onOpen(opened, null);
    }

    @SuppressWarnings("unchecked")
    private void receives(String text) {
        ((MessageHandler.Partial<ByteBuffer>) handlers.get(ByteBuffer.class))
                .onMessage(ByteBuffer.wrap(text.getBytes(StandardCharsets.UTF_8)), true);
    }

    private String happens() throws InterruptedException {
        return session.poll(10, TimeUnit.SECONDS);
    }

    @Test
    void itsThreadWaitsUntilTheAppHasRead() throws Exception {
        connect();
        receives("one");
        app.flow = WebSocketTunnel.WAIT;
        Thread reading = new Thread(() -> receives("two"));
        reading.start();
        app.hears("binary one", "binary two");
        reading.join(50);
        assertTrue(reading.isAlive());
        app.tunnel.drained();
        reading.join(10_000);
        assertFalse(reading.isAlive());
        assertTrue(session.isEmpty());
        // Once more, and the app does not read at all: 1013, "try again later".
        reading = new Thread(() -> receives("three"));
        reading.start();
        app.hears("binary three");
        reading.interrupt();
        assertEquals("close 1013", happens());
    }

    @Test
    void aMessageOnItsWayHoldsTheNextOneUp() throws Exception {
        connect();
        app.awaitClient();
        assertFalse(app.tunnel.message(WebSocketTunnel.TEXT, new byte[0]));
        assertEquals("sendText", happens());
        sending.onResult(new SendResult());
        app.awaitClient();
        // It could not be sent: the client is gone.
        assertFalse(app.tunnel.message(WebSocketTunnel.BINARY, new byte[0]));
        sending.onResult(new SendResult(new IOException("reset")));
        app.hears("gone");
        app.awaitClient();
        // Nor can a control frame.
        failure = new IOException("reset");
        app.tunnel.message(WebSocketTunnel.PING, new byte[0]);
        app.hears("gone");
        app.awaitClient();
        // Nor a goodbye.
        app.leaves(1000, "");
        app.hears("gone");
    }

    @Test
    void theServerMayRefuseWhatTheAppHasAccepted() throws Exception {
        serve(stub(ServerContainer.class, (self, method, args) -> {
            response.sendError(400);
            return null;
        }));
        app.hears("gone");
        assertEquals(400, response.getStatus());
        assertThrows(IllegalStateException.class, () -> serve(stub(ServerContainer.class, (self, method, args) -> {
            throw new DeploymentException("no");
        })));
        app.hears("gone");
    }
}
