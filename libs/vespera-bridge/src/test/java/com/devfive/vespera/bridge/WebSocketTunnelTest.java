package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;

/** What passes between the two ends of a WebSocket, whatever server is at one of them. */
class WebSocketTunnelTest {

    private final FakeWebSocketApp app = new FakeWebSocketApp();
    private final WebSocketTunnel tunnel = opened();
    private final List<String> client = new ArrayList<>();
    private final WebSocketTunnel.Client there = new WebSocketTunnel.Client() {
        @Override
        public boolean message(int kind, byte[] payload) {
            client.add("message " + kind);
            return true;
        }

        @Override
        public void pause() {
            client.add("pause");
        }

        @Override
        public void resume() {
            client.add("resume");
        }

        @Override
        public void closed() {
            client.add("closed");
        }
    };

    private WebSocketTunnel opened() {
        WebSocketTunnel opened = new WebSocketTunnel(app);
        byte[] request = "\0\0\0\2{}".getBytes(StandardCharsets.UTF_8);
        assertTrue(WebSocketTunnel.accepted(opened.open(request).join()));
        return opened;
    }

    private boolean received(String text) {
        byte[] payload = text.getBytes(StandardCharsets.UTF_8);
        return tunnel.received(WebSocketTunnel.TEXT, true, payload, payload.length);
    }

    @Test
    void aClientIsPausedAndResumedOnce() throws Exception {
        tunnel.connect(there);
        app.awaitClient();
        assertTrue(received("1"));
        app.flow = WebSocketTunnel.WAIT;
        assertFalse(received("2"));
        // A server may still have a message at hand.
        assertFalse(received("3"));
        assertEquals(List.of("pause"), client);
        tunnel.drained();
        tunnel.drained();
        assertEquals(List.of("pause", "resume"), client);
        app.hears("text 1", "text 2", "text 3");
        // The app is done with it before the server has heard that it is to wait.
        FakeWebSocketApp quick = new FakeWebSocketApp();
        WebSocketTunnel[] other = new WebSocketTunnel[1];
        other[0] = new WebSocketTunnel(new WebSocketTunnel.Natives() {
            @Override
            public long open(java.util.concurrent.CompletableFuture<byte[]> answer, byte[] request,
                    WebSocketTunnel tunnel, long id) {
                return quick.open(answer, request, tunnel, id);
            }

            @Override
            public int message(long id, int kind, boolean last, byte[] payload, int length) {
                other[0].drained();
                return WebSocketTunnel.WAIT;
            }

            @Override
            public void resume(long id) {}

            @Override
            public void hangUp(long id) {}
        });
        client.clear();
        other[0].connect(there);
        assertTrue(other[0].received(WebSocketTunnel.TEXT, true, new byte[0], 0));
        assertEquals(List.of(), client);
    }

    /** It has nothing to read any more, so nobody waits for it. */
    @Test
    void anAppThatIsGoneHoldsNobodyUp() {
        tunnel.connect(there);
        app.flow = WebSocketTunnel.WAIT;
        assertFalse(received("1"));
        tunnel.closed();
        assertEquals(List.of("pause", "resume", "closed"), client);
    }

    @Test
    void theAppMayBeGoneBeforeTheClientIsThere() {
        tunnel.closed();
        tunnel.connect(there);
        assertEquals(List.of("closed"), client);
        assertEquals(null, app.heard.poll());
    }

    @Test
    void aClientThatNeverComesIsGivenUp() throws Exception {
        tunnel.expectClient(20);
        app.hears("gone");
        FakeWebSocketApp other = new FakeWebSocketApp();
        WebSocketTunnel connected = new WebSocketTunnel(other);
        connected.connect(there);
        connected.expectClient(1);
        Thread.sleep(50);
        assertTrue(other.heard.isEmpty());
    }

    @Test
    void aGoodbyeHasACodeAndAReason() throws Exception {
        tunnel.hangUp(4001, "잘 가");
        app.hears("close 4001 잘 가", "gone");
        tunnel.hangUp(1000, null);
        app.hears("close 1000 ", "gone");
        // Without a code, which is not a code that is sent.
        tunnel.hangUp(WebSocketTunnel.NO_CODE, "");
        app.hears("close 0 ", "gone");
        // Without a word.
        tunnel.hangUp(WebSocketTunnel.LOST, "");
        app.hears("gone");

        assertEquals(1000, WebSocketTunnel.code(new byte[0], 1000));
        assertEquals(1000, WebSocketTunnel.code(new byte[1], 1000));
        assertEquals(65535, WebSocketTunnel.code(new byte[] {-1, -1}, 1000));
        assertEquals("", WebSocketTunnel.reason(new byte[126]));
        assertArrayEquals(new byte[123],
                WebSocketTunnel.reason(new byte[125]).getBytes(StandardCharsets.UTF_8));
    }
}
