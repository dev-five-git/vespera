package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Stands in for the Rust app with a WebSocket route: answers handshakes, and keeps what it is told.
 * It speaks through {@link #tunnel}, as the native library does.
 */
final class FakeWebSocketApp implements WebSocketTunnel.Natives {

    private static final ObjectMapper JSON = new ObjectMapper();

    /** What it hears, in order. {@code resume} is not among it: it only frees {@link #canSend}. */
    final BlockingQueue<String> heard = new LinkedBlockingQueue<>();
    /** Whose client can take a message (again). One that has left may have said so more than once. */
    private final BlockingQueue<Long> canSend = new LinkedBlockingQueue<>();
    /** The headers of its {@code 101}. */
    volatile String headers = "\"sec-websocket-accept\":\"of the app\"";
    /** Its answer to a handshake it does not accept. */
    volatile byte[] refusal;
    /** Whether it reads slowly: it has every message wait, and has read them a moment later. */
    volatile boolean slow;
    /** What {@link #message} answers. */
    volatile int flow;
    /** The bytes of all messages. */
    final AtomicLong bytes = new AtomicLong();
    /** What it says as soon as it can. */
    volatile String greeting;
    /** Built without the feature. */
    volatile boolean unlinked;
    /** The handshakes it was asked for. */
    volatile int asked;
    volatile JsonNode handshake;
    volatile WebSocketTunnel tunnel;
    /** The number of {@link #tunnel}. */
    private volatile long current;

    @Override
    public long open(CompletableFuture<byte[]> answer, byte[] request, WebSocketTunnel opened, long id) {
        asked++;
        if (unlinked) {
            throw new UnsatisfiedLinkError("open0");
        }
        try {
            handshake = JSON.readTree(request, 4, VesperaWireCodec.readHeaderLength(request));
        } catch (IOException impossible) {
            throw new UncheckedIOException(impossible);
        }
        tunnel = opened;
        current = id;
        byte[] wire = refusal != null ? refusal
                : ("\0\0\0\0{\"v\":1,\"status\":101,\"headers\":{" + headers + "}}").getBytes(StandardCharsets.UTF_8);
        if (refusal == null) {
            wire[3] = (byte) (wire.length - 4);
            wire[2] = (byte) (wire.length - 4 >> 8);
        }
        // On a thread of its own, like Tokio's.
        CompletableFuture.runAsync(() -> answer.complete(wire));
        return 0;
    }

    @Override
    public int message(long id, int kind, boolean last, byte[] payload, int length) {
        String name = switch (kind) {
            case WebSocketTunnel.TEXT -> "text";
            case WebSocketTunnel.BINARY -> "binary";
            case WebSocketTunnel.CLOSE -> "close";
            case WebSocketTunnel.PING -> "ping";
            case WebSocketTunnel.PONG -> "pong";
            default -> "kind " + kind;
        };
        String text = kind != WebSocketTunnel.CLOSE ? new String(payload, 0, length, StandardCharsets.UTF_8)
                : WebSocketTunnel.code(payload, 0) + " " + WebSocketTunnel.reason(payload);
        bytes.addAndGet(length);
        heard.add(name + " " + (text.length() > 40 ? "of " + length : text) + (last ? "" : " .."));
        if (slow && kind != WebSocketTunnel.CLOSE) {
            CompletableFuture.runAsync(tunnel::drained);
            return WebSocketTunnel.WAIT;
        }
        return flow;
    }

    @Override
    public void resume(long id) {
        String first = greeting;
        if (first != null) {
            greeting = null;
            tunnel.message(WebSocketTunnel.TEXT, first.getBytes(StandardCharsets.UTF_8));
            return;
        }
        canSend.add(id);
    }

    @Override
    public void hangUp(long id) {
        heard.add("gone");
    }

    /** The next thing it hears. */
    String hears() throws InterruptedException {
        return heard.poll(10, TimeUnit.SECONDS);
    }

    /** Waits until the client is there, or has taken the message before. */
    void awaitClient() throws InterruptedException {
        Long ready;
        do {
            ready = canSend.poll(10, TimeUnit.SECONDS);
            assertNotNull(ready, "the client takes nothing");
        } while (ready != current);
    }

    /** Sends one message and waits until the client has taken it. */
    void sends(int kind, byte[] payload) throws InterruptedException {
        if (!tunnel.message(kind, payload)) {
            awaitClient();
        }
    }

    void sends(int kind, String payload) throws InterruptedException {
        sends(kind, payload.getBytes(StandardCharsets.UTF_8));
    }

    /** Says goodbye and lets go. */
    void leaves(int code, String reason) {
        byte[] close = ("\0\0" + reason).getBytes(StandardCharsets.UTF_8);
        close[0] = (byte) (code >> 8);
        close[1] = (byte) code;
        tunnel.message(WebSocketTunnel.CLOSE, code == 0 ? new byte[0] : close);
        tunnel.closed();
    }

    /** It hears just this. */
    void hears(String... expected) throws InterruptedException {
        for (String one : expected) {
            assertEquals(one, hears());
        }
    }
}
