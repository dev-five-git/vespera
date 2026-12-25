package kr.go.demo;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import com.devfive.vespera.bridge.VesperaBridge;
import java.io.ByteArrayOutputStream;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.net.http.WebSocket;
import java.net.http.WebSocketHandshakeException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.CompletionStage;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.boot.test.context.SpringBootTest;

/**
 * A WebSocket route of the Rust app ({@code src/routes/ws.rs}) through the servlet proxy: the
 * autoconfigured Tomcat, with two threads, and the real cdylib.
 */
@SpringBootTest(classes = DemoApplication.class,
        webEnvironment = SpringBootTest.WebEnvironment.RANDOM_PORT,
        properties = {"server.tomcat.threads.max=2", "server.tomcat.threads.min-spare=1"})
class WebSocketE2ETest {

    static {
        VesperaBridge.init("rust_jni_demo");
    }

    @Value("${local.server.port}")
    int port;

    private final HttpClient http = HttpClient.newHttpClient();

    /** Whole messages, in the order they come. */
    private static final class Client implements WebSocket.Listener {
        final BlockingQueue<byte[]> heard = new LinkedBlockingQueue<>();
        final CompletableFuture<String> end = new CompletableFuture<>();
        private final ByteArrayOutputStream parts = new ByteArrayOutputStream();
        WebSocket socket;

        private CompletionStage<?> part(WebSocket from, ByteBuffer data, boolean last) {
            byte[] bytes = new byte[data.remaining()];
            data.get(bytes);
            parts.writeBytes(bytes);
            if (last) {
                heard.add(parts.toByteArray());
                parts.reset();
            }
            from.request(1);
            return null;
        }

        @Override
        public CompletionStage<?> onText(WebSocket from, CharSequence data, boolean last) {
            return part(from, StandardCharsets.UTF_8.encode(data.toString()), last);
        }

        @Override
        public CompletionStage<?> onBinary(WebSocket from, ByteBuffer data, boolean last) {
            return part(from, data, last);
        }

        @Override
        public CompletionStage<?> onClose(WebSocket from, int code, String reason) {
            end.complete(code + " " + reason);
            return null;
        }

        @Override
        public void onError(WebSocket from, Throwable failure) {
            end.completeExceptionally(failure);
        }

        void says(String text) {
            socket.sendText(text, true).join();
        }

        void says(byte[] bytes) {
            socket.sendBinary(ByteBuffer.wrap(bytes), true).join();
        }

        byte[] hears() throws InterruptedException {
            return heard.poll(20, TimeUnit.SECONDS);
        }

        String hearsText() throws InterruptedException {
            return new String(hears(), StandardCharsets.UTF_8);
        }

        String end() throws Exception {
            return end.get(20, TimeUnit.SECONDS);
        }
    }

    private Client connect(String... headers) {
        Client client = new Client();
        WebSocket.Builder builder = http.newWebSocketBuilder().subprotocols("other", "echo");
        for (int i = 0; i < headers.length; i += 2) {
            builder.header(headers[i], headers[i + 1]);
        }
        client.socket = builder.buildAsync(URI.create("ws://127.0.0.1:" + port + "/ws/echo"), client).join();
        return client;
    }

    @Test
    void theAppAnswersEveryMessage() throws Exception {
        Client client = connect();
        assertEquals("echo", client.socket.getSubprotocol());
        client.says("안녕");
        assertEquals("안녕", client.hearsText());
        client.says(new byte[] {0, 1, -1});
        assertArrayEquals(new byte[] {0, 1, -1}, client.hears());
        // In parts, between which there is a ping.
        client.socket.sendText("한", false).join();
        client.socket.sendPing(ByteBuffer.allocate(4)).join();
        client.socket.sendText("글", true).join();
        assertEquals("한글", client.hearsText());
        String large = "가나다라".repeat(300_000);
        client.says(large);
        assertEquals(large, client.hearsText());
        client.socket.sendClose(WebSocket.NORMAL_CLOSURE, "bye").join();
        assertEquals("1000 bye", client.end());
    }

    @Test
    void eitherSideMayLeave() throws Exception {
        Client client = connect();
        client.says("bye");
        assertEquals("4000 as you wish", client.end());
        client = connect();
        client.says("panic");
        assertEquals("1011 ", client.end());
        // The app hears of it, and nothing is left that could answer the next one.
        connect().socket.abort();
        client = connect();
        client.says("still here");
        assertEquals("still here", client.hearsText());
        client.socket.abort();
    }

    /** Both sides send much more than fits in between. */
    @Test
    void thousandsOfMessagesKeepTheirOrder() throws Exception {
        Client client = connect();
        int messages = 2_000;
        CompletableFuture<Void> sending = CompletableFuture.runAsync(() -> {
            for (int i = 0; i < messages; i++) {
                client.says(ByteBuffer.allocate(10_000).putInt(i).array());
            }
        });
        for (int i = 0; i < messages; i++) {
            byte[] message = client.hears();
            assertEquals(10_000, message.length);
            assertEquals(i, ByteBuffer.wrap(message).getInt());
        }
        sending.join();
        client.socket.abort();
    }

    /** Fifty of them, on a server with two threads. */
    @Test
    void anOpenOneHoldsNoThread() throws Exception {
        List<Client> clients = new ArrayList<>();
        for (int i = 0; i < 50; i++) {
            clients.add(connect());
        }
        for (int round = 0; round < 3; round++) {
            for (Client client : clients) {
                client.says("round " + round);
            }
            for (Client client : clients) {
                assertEquals("round " + round, client.hearsText());
            }
        }
        HttpResponse<String> health = http.send(
                HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/health")).build(),
                HttpResponse.BodyHandlers.ofString());
        assertEquals(200, health.statusCode());
        clients.forEach(client -> client.socket.abort());
    }

    @Test
    void aPageOfAnotherServerIsRefused() throws Exception {
        CompletionException refused = assertThrows(CompletionException.class,
                () -> connect("Origin", "https://evil.example.com"));
        assertEquals(403, ((WebSocketHandshakeException) refused.getCause()).getResponse().statusCode());
        connect("Origin", "http://127.0.0.1:" + port).socket.abort();
    }

    /** A request that is not a handshake is answered by the app. */
    @Test
    void anOrdinaryRequestIsRefusedByTheApp() throws Exception {
        HttpResponse<String> response = http.send(
                HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/ws/echo")).build(),
                HttpResponse.BodyHandlers.ofString());
        assertEquals(400, response.statusCode());
    }
}
