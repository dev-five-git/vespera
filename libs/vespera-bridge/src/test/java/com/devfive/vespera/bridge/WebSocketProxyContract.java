package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.WebSocket;
import java.net.http.WebSocketHandshakeException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.CompletionStage;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * What a client and the app see of each other through a proxy, on a real server with the JDK's
 * WebSocket client. {@link FakeWebSocketApp} stands in for the native library.
 */
abstract class WebSocketProxyContract {

    static final HttpClient HTTP = HttpClient.newHttpClient();
    /** What the app answers to a request that arrives the way of any other. */
    static final int ORDINARY = 426;

    private static final byte[] HANDSHAKE = """
            GET /chat?room=1 HTTP/1.1
            Host: localhost
            Upgrade: WebSocket
            Connection: keep-alive, Upgrade
            Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==
            Sec-WebSocket-Version: 13
            Sec-WebSocket-Protocol: chat.v1, chat.v2
            Sec-WebSocket-Extensions: permessage-deflate
            Cookie: a=1

            """.replace("\n", "\r\n").getBytes(StandardCharsets.US_ASCII);

    /** How many messages {@link #sendAll} sends, and how long they are. */
    private static final int MESSAGES = 40;
    private static final int MESSAGE = 64 * 1024;

    final FakeWebSocketApp app = new FakeWebSocketApp();
    /** The proxy's own events. */
    final BlockingQueue<DispatchEvent> events = new LinkedBlockingQueue<>();

    private final List<Client> clients = new ArrayList<>();

    /** Starts the server: a proxy in front of {@link #app} that lets {@code origins} in as well. */
    abstract int start(String... origins) throws Exception;

    abstract void stop() throws Exception;

    @AfterEach
    void leave() throws Exception {
        for (Client client : clients) {
            client.socket.abort();
        }
        stop();
    }

    /** What the JDK's client hears. It takes one message at a time, as soon as it can. */
    static final class Client implements WebSocket.Listener {
        final BlockingQueue<String> heard = new LinkedBlockingQueue<>();
        WebSocket socket;

        String hears() throws InterruptedException {
            return heard.poll(10, TimeUnit.SECONDS);
        }

        private CompletionStage<?> heard(WebSocket from, String what) {
            heard.add(what);
            from.request(1);
            return null;
        }

        @Override
        public CompletionStage<?> onText(WebSocket from, CharSequence data, boolean last) {
            return heard(from, "text " + data + (last ? "" : " .."));
        }

        @Override
        public CompletionStage<?> onBinary(WebSocket from, ByteBuffer data, boolean last) {
            return heard(from, "binary " + StandardCharsets.UTF_8.decode(data) + (last ? "" : " .."));
        }

        @Override
        public CompletionStage<?> onPing(WebSocket from, ByteBuffer data) {
            return heard(from, "ping " + StandardCharsets.UTF_8.decode(data));
        }

        @Override
        public CompletionStage<?> onPong(WebSocket from, ByteBuffer data) {
            return heard(from, "pong " + StandardCharsets.UTF_8.decode(data));
        }

        @Override
        public CompletionStage<?> onClose(WebSocket from, int code, String reason) {
            return heard(from, "close " + code + " " + reason);
        }

        @Override
        public void onError(WebSocket from, Throwable failure) {
            heard.add("error " + failure);
        }
    }

    Client connect(int port, String... headers) throws Exception {
        Client client = new Client();
        WebSocket.Builder builder = HTTP.newWebSocketBuilder();
        for (int i = 0; i < headers.length; i += 2) {
            builder.header(headers[i], headers[i + 1]);
        }
        try {
            client.socket = builder.subprotocols("chat.v1", "chat.v2")
                    .buildAsync(URI.create("ws://127.0.0.1:" + port + "/chat?room=1"), client).join();
        } catch (CompletionException refused) {
            throw (Exception) refused.getCause();
        }
        clients.add(client);
        return client;
    }

    int refused(int port, String... headers) {
        return assertThrows(WebSocketHandshakeException.class, () -> connect(port, headers)).getResponse()
                .statusCode();
    }

    @Test
    void theAppAnswersTheHandshake() throws Exception {
        app.headers = "\"sec-websocket-accept\":\"of the app\",\"connection\":\"upgrade\",\"upgrade\":\"websocket\","
                + "\"sec-websocket-protocol\":\"chat.v2\",\"x-from-app\":\"yes\"";
        int port = start();
        try (Socket socket = new Socket(InetAddress.getLoopbackAddress(), port)) {
            socket.getOutputStream().write(HANDSHAKE);
            BufferedReader in = new BufferedReader(new InputStreamReader(socket.getInputStream()));
            assertTrue(in.readLine().startsWith("HTTP/1.1 101"));
            List<String> headers = new ArrayList<>();
            for (String line = in.readLine(); !line.isEmpty(); line = in.readLine()) {
                headers.add(line.toLowerCase(Locale.ROOT));
            }
            assertTrue(headers.removeIf(line -> line.startsWith("x-request-id: ")), headers.toString());
            // Tomcat's own.
            headers.removeIf(line -> line.startsWith("date: ") || line.startsWith("keep-alive: "));
            headers.replaceAll(line -> line.replace("upgrade, keep-alive", "upgrade"));
            headers.sort(null);
            assertEquals(List.of("connection: upgrade",
                    "sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo=", "sec-websocket-protocol: chat.v2",
                    "upgrade: websocket", "x-from-app: yes"), headers);
            // Of the handshake, not of the WebSocket: that is still open.
            assertEquals(101, events.poll(10, TimeUnit.SECONDS).status());
        }
        assertEquals("GET", app.handshake.get("method").asText());
        String query = app.handshake.path("query").asText();
        assertEquals("/chat?room=1", app.handshake.get("path").asText() + (query.isEmpty() ? "" : "?" + query));
        assertEquals("a=1", app.handshake.get("headers").get("cookie").asText());
        assertEquals("dGhlIHNhbXBsZSBub25jZQ==", app.handshake.get("headers").get("sec-websocket-key").asText());
        app.hears("gone");
        assertEquals(List.of(), List.copyOf(events));
    }

    @Test
    void messagesPassBothWays() throws Exception {
        app.headers = "\"sec-websocket-protocol\":\"chat.v2\"";
        Client client = connect(start());
        assertEquals("chat.v2", client.socket.getSubprotocol());
        client.socket.sendText("안녕", true).join();
        client.socket.sendBinary(ByteBuffer.wrap("bytes".getBytes(StandardCharsets.UTF_8)), true).join();
        client.socket.sendPong(ByteBuffer.wrap("alive".getBytes(StandardCharsets.UTF_8))).join();
        client.socket.sendText("", true).join();
        app.hears("text 안녕", "binary bytes", "pong alive", "text ");
        // The server answers a ping of the client itself.
        client.socket.sendPing(ByteBuffer.wrap("ping".getBytes(StandardCharsets.UTF_8))).join();
        assertEquals("pong ping", client.hears());

        app.awaitClient();
        app.sends(WebSocketTunnel.TEXT, "하나");
        app.sends(WebSocketTunnel.BINARY, "two");
        app.sends(WebSocketTunnel.PING, "you?");
        app.sends(WebSocketTunnel.PONG, "me");
        app.sends(WebSocketTunnel.TEXT, "");
        for (String expected : new String[] {"text 하나", "binary two", "ping you?", "pong me", "text "}) {
            assertEquals(expected, client.hears());
        }
        // The client has answered the ping.
        assertEquals("pong you?", app.hears());
        client.socket.sendClose(4001, "bye").join();
        app.hears("close 4001 bye", "gone");
        assertTrue(client.hears().startsWith("close "));
        // The app says goodbye as well: the client has left by then.
        app.leaves(4001, "bye");
    }

    @Test
    void aClientMayLeaveWithoutAWord() throws Exception {
        int port = start();
        connect(port).socket.abort();
        app.hears("gone");
        // Of an app that has noticed: nothing happens.
        app.tunnel.closed();
    }

    @Test
    void theAppSaysGoodbye() throws Exception {
        int port = start();
        Client client = connect(port);
        app.awaitClient();
        app.leaves(4002, "done");
        assertEquals("close 4002 done", client.hears());
        client = connect(port);
        app.awaitClient();
        app.leaves(0, "");
        assertEquals("close 1000 ", client.hears());
    }

    @Test
    void anAppThatIsGoneIsAnError() throws Exception {
        Client client = connect(start());
        app.tunnel.closed();
        assertEquals("close 1011 ", client.hears());
    }

    @Test
    void theAppRefuses() throws Exception {
        app.refusal = ServletProxyFakes.wire("\"content-type\":\"text/plain\"", "no".getBytes(StandardCharsets.UTF_8));
        WebSocketHandshakeException refused = assertThrows(WebSocketHandshakeException.class, () -> connect(start()));
        assertEquals(200, refused.getResponse().statusCode());
        assertEquals("text/plain", refused.getResponse().headers().firstValue("content-type").orElse(null));
        assertEquals(200, events.poll(10, TimeUnit.SECONDS).status());
    }

    @Test
    void aPageOfAnotherServerIsRefused() throws Exception {
        int port = start("https://app.example.com/");
        assertEquals(403, refused(port, "Origin", "https://evil.example.com"));
        assertEquals(403, refused(port, "Origin", "null"));
        assertEquals(403, refused(port, "Origin", "http://127.0.0.1:1"));
        assertEquals(0, app.asked);
        connect(port, "Origin", "https://APP.example.com");
        connect(port, "Origin", "http://127.0.0.1:" + port);
        assertEquals(2, app.asked);
    }

    @Test
    void everyPageMayBeLetIn() throws Exception {
        connect(start("*"), "Origin", "null");
        assertEquals(1, app.asked);
    }

    /** The handshake is a request like any other then, once and for all. */
    @Test
    void aNativeLibraryWithoutWebSocketsIsAskedOnce() throws Exception {
        app.unlinked = true;
        int port = start();
        assertEquals(ORDINARY, refused(port));
        assertEquals(ORDINARY, refused(port, "Origin", "https://evil.example.com"));
        assertEquals(1, app.asked);
    }

    @Test
    void theAppMaySpeakFirst() throws Exception {
        app.greeting = "hello";
        assertEquals("text hello", connect(start()).hears());
    }

    /** The app has much to read: the server stops reading, and what the client sends has to wait. */
    @Test
    void aBusyAppIsNotGivenMore() throws Exception {
        Client client = connect(start());
        app.flow = WebSocketTunnel.WAIT;
        CompletableFuture<Void> sent = CompletableFuture.runAsync(() -> sendAll(client));
        assertTrue(app.hears().startsWith("binary "));
        // One message, or what a buffer of the server holds.
        Thread.sleep(300);
        assertTrue(app.bytes.get() <= MESSAGE, "read on: " + app.bytes.get());
        app.flow = 0;
        app.tunnel.drained();
        sent.get(10, TimeUnit.SECONDS);
        awaitAll();
    }

    /** It has read everything just as it is told to wait, over and over. */
    @Test
    void aSlowAppGetsEverything() throws Exception {
        app.slow = true;
        Client client = connect(start());
        sendAll(client);
        awaitAll();
        client.socket.sendClose(1000, "").join();
        String last;
        do {
            last = app.hears();
            assertNotNull(last, "no goodbye");
        } while (last.startsWith("binary "));
        assertEquals("close 1000 ", last);
    }

    private static void sendAll(Client client) {
        for (int i = 0; i < MESSAGES; i++) {
            client.socket.sendBinary(ByteBuffer.allocate(MESSAGE), true).join();
        }
    }

    private void awaitAll() throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20);
        while (app.bytes.get() < (long) MESSAGES * MESSAGE && System.nanoTime() < deadline) {
            Thread.sleep(5);
        }
        assertEquals((long) MESSAGES * MESSAGE, app.bytes.get());
    }

    /** A client that does not read holds up nobody but its own messages. */
    @Test
    void aSlowClientHoldsUpTheApp() throws Exception {
        int port = start();
        try (Socket socket = new Socket()) {
            socket.setReceiveBufferSize(8 * 1024);
            socket.connect(new InetSocketAddress(InetAddress.getLoopbackAddress(), port));
            socket.getOutputStream().write(HANDSHAKE);
            app.awaitClient();
            byte[] large = new byte[1 << 20];
            int sent = 0;
            boolean another = true;
            while (another && sent < 200) {
                sent++;
                long before = System.nanoTime();
                another = app.tunnel.message(WebSocketTunnel.BINARY, large);
                assertTrue(System.nanoTime() - before < TimeUnit.SECONDS.toNanos(2), "blocked");
            }
            assertFalse(another, "200 MiB for a client that does not read");
            // It reads.
            byte[] buffer = new byte[1 << 16];
            for (long bytes = 0; bytes < (long) sent << 20; ) {
                int read = socket.getInputStream().read(buffer);
                assertTrue(read > 0);
                bytes += read;
            }
            app.awaitClient();
        }
        app.hears("gone");
    }
}
