package com.devfive.vespera.bridge;

import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/**
 * One WebSocket between a client of the server and the Rust app. The server speaks the protocol
 * with the client; what passes here are messages, those of the client through {@link #received} and
 * those of the app through {@link Client#message}.
 *
 * <ol>
 *   <li>{@link #open} sends the app the handshake, a request like any other. Unless the answer is
 *       {@code 101} ({@link #accepted}) it is an ordinary response, and that was all.</li>
 *   <li>The server finishes the handshake and calls {@link #connect}. The app is heard only from
 *       then on. {@link #expectClient} sees to a client that never gets that far.</li>
 *   <li>The client leaves ({@link #hangUp}), or the app does ({@link Client#closed}).</li>
 * </ol>
 *
 * <p>Rust knows a WebSocket by its number, and forgets it when the app has let go of it: a call that
 * comes too late does nothing.
 *
 * <p>Package-private: an internal collaborator of both proxies.
 */
final class WebSocketTunnel {

    /** The kinds of a message are the opcodes of RFC 6455 (5.2). */
    static final int TEXT = 1;
    static final int BINARY = 2;
    /** Its payload is empty, or a status code (two bytes, big-endian) and a reason. */
    static final int CLOSE = 8;
    static final int PING = 9;
    static final int PONG = 10;

    /** The code of a {@link #CLOSE} without one. It is never sent. */
    static final int NO_CODE = 1005;
    /** The code a server reports for a client that left without a {@link #CLOSE}. It is never sent. */
    static final int LOST = 1006;

    /** How long a client has to finish a handshake that the app has accepted. */
    static final long HANDSHAKE_MILLIS = 30_000;

    /** What the server does with the client. */
    interface Client {
        /**
         * Sends a message of the app. Called on a thread that runs the app and must not block it, for
         * one message at a time.
         *
         * @return whether another one can follow at once; if not, after {@link WebSocketTunnel#resume}
         */
        boolean message(int kind, byte[] payload);

        /** Reads nothing more from the client for now: the app has much to read already. */
        void pause();

        /** Reads on after {@link #pause}. May be called on a thread that runs the app. */
        void resume();

        /** Closes the connection: the app is gone. Called on a thread that ran the app. */
        void closed();
    }

    /** The native calls, or what stands in for them in a test. */
    interface Natives {
        /** @return the token that cancels the handshake, like {@link AsyncDispatch#dispatch} */
        long open(CompletableFuture<byte[]> answer, byte[] request, WebSocketTunnel tunnel, long id);

        int message(long id, int kind, boolean last, byte[] payload, int length);

        void resume(long id);

        void hangUp(long id);
    }

    static final Natives JNI = new Natives() {
        @Override
        public long open(CompletableFuture<byte[]> answer, byte[] request, WebSocketTunnel tunnel, long id) {
            return open0(answer, request, tunnel, id);
        }

        @Override
        public int message(long id, int kind, boolean last, byte[] payload, int length) {
            return message0(id, kind, last, payload, length);
        }

        @Override
        public void resume(long id) {
            resume0(id);
        }

        @Override
        public void hangUp(long id) {
            hangUp0(id);
        }
    };

    /** What {@link Natives#message} answers when {@link #drained()} will follow. */
    static final int WAIT = 1;

    private static final AtomicLong IDS = new AtomicLong();

    private final long id = IDS.incrementAndGet();
    private final Natives natives;
    /** Completed by {@link #connect}. */
    private final CompletableFuture<Void> connected = new CompletableFuture<>();

    // All written under the lock of this object.
    private volatile Client client;
    /** How often the app has read all there was. */
    private volatile long drains;
    private boolean paused;
    private boolean closed;

    WebSocketTunnel(Natives natives) {
        this.natives = natives;
    }

    /**
     * Sends the app the handshake {@code request}, encoded like any other. Its {@code connection}
     * and {@code upgrade} headers may be missing.
     *
     * @throws UnsatisfiedLinkError when the native library was built without WebSockets
     */
    AsyncDispatch.ListeningFuture open(byte[] request) {
        AsyncDispatch.ListeningFuture answer = new AsyncDispatch.ListeningFuture(AsyncDispatch::cancel0);
        answer.link(natives.open(answer, request, this, id));
        return answer;
    }

    /** Whether the wire response to {@link #open} says that the app has a WebSocket now. */
    static boolean accepted(byte[] answer) {
        int headerLength = VesperaWireCodec.readHeaderLength(answer);
        return WireHeaderReader.apply(answer, 4, headerLength, (name, value) -> { }) == 101;
    }

    /** Hangs up when the client is not {@linkplain #connect connected} within {@code millis}. */
    void expectClient(long millis) {
        connected.orTimeout(millis, TimeUnit.MILLISECONDS).exceptionally(late -> {
            hangUp();
            return null;
        });
    }

    /** The handshake is complete, {@code there} is the client. */
    void connect(Client there) {
        boolean tooLate;
        synchronized (this) {
            client = there;
            tooLate = closed;
        }
        connected.complete(null);
        if (tooLate) {
            there.closed();
        } else {
            resume();
        }
    }

    /**
     * The client sent a message: the first {@code length} bytes of {@code payload}, or a part of a
     * text or binary one, {@code last} or not. {@link Client#pause} is called within this when the
     * app cannot keep up.
     *
     * @return whether more can follow at once; if not, after {@link Client#resume}
     */
    boolean received(int kind, boolean last, byte[] payload, int length) {
        long before = drains;
        if (natives.message(id, kind, last, payload, length) != WAIT) {
            return true;
        }
        synchronized (this) {
            // Otherwise the app has read it by now, and that was the only time it says so.
            if (drains == before && !paused) {
                paused = true;
                client.pause();
            }
            return !paused;
        }
    }

    /** The app can send (another) message. */
    void resume() {
        natives.resume(id);
    }

    /** The client is gone. */
    void hangUp() {
        natives.hangUp(id);
    }

    /** The client left with {@code code}, which may be {@link #NO_CODE} or {@link #LOST}. */
    void hangUp(int code, String reason) {
        if (code != LOST) {
            byte[] text = reason == null ? new byte[0] : reason.getBytes(StandardCharsets.UTF_8);
            byte[] close = new byte[code == NO_CODE ? 0 : 2 + text.length];
            if (close.length > 0) {
                close[0] = (byte) (code >> 8);
                close[1] = (byte) code;
                System.arraycopy(text, 0, close, 2, text.length);
            }
            natives.message(id, CLOSE, true, close, close.length);
        }
        hangUp();
    }

    /** The status code of a {@link #CLOSE}, or {@code missing}. */
    static int code(byte[] close, int missing) {
        return close.length < 2 ? missing : (close[0] & 0xff) << 8 | close[1] & 0xff;
    }

    /** The reason of a {@link #CLOSE}, unless it is longer than one can be (RFC 6455, 5.5). */
    static String reason(byte[] close) {
        return close.length <= 2 || close.length > 125 ? ""
                : new String(Arrays.copyOfRange(close, 2, close.length), StandardCharsets.UTF_8);
    }

    // ── Called by Rust (jni_impl_ws.rs) ───────────────────────────────────

    /** {@link Client#message}. An exception means that the client is gone. */
    boolean message(int kind, byte[] payload) {
        return client.message(kind, payload);
    }

    /** The app has read all it was given, after a {@link #WAIT}. */
    synchronized void drained() {
        drains++;
        if (paused) {
            paused = false;
            client.resume();
        }
    }

    /** The app is gone, maybe before the client is there. Nothing is called after this. */
    void closed() {
        // Whoever waits for the app reads on: what the client sends now goes nowhere.
        drained();
        Client there;
        synchronized (this) {
            closed = true;
            there = client;
        }
        if (there != null) {
            there.closed();
        }
    }

    /**
     * Dispatches the handshake: {@code AsyncDispatch.dispatch0}, with {@code tunnel} for what comes
     * from the app after a {@code 101}.
     */
    private static native long open0(CompletableFuture<byte[]> answer, byte[] request,
            WebSocketTunnel tunnel, long id);

    /** @return {@code 0}, {@link #WAIT}, or {@code 2} when the app is gone */
    private static native int message0(long id, int kind, boolean last, byte[] payload, int length);

    private static native void resume0(long id);

    private static native void hangUp0(long id);
}
