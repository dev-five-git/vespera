package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletResponseWrapper;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.LongAdder;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;

/**
 * Everything that touches the pooled direct buffers at once, on real threads:
 * proxied requests whose body streams and response wrappers dispatch again,
 * overflows fetched from the stash or re-dispatched, clients that go away,
 * native calls that fail, and a sweeper that claims every park it sees.
 *
 * <p>Every request must reach the native side, and every response its client,
 * byte for byte, and every native address handed out must be that of the
 * buffer it is used with. {@code -Dvespera.stress.millis=600000} searches for
 * longer than the suite does.
 */
@Timeout(value = 30, unit = TimeUnit.MINUTES)
class PooledBufferStressTest {
    private static final long MILLIS = Long.getLong("vespera.stress.millis", 1_200);

    private final Map<String, LongAdder> events = new java.util.concurrent.ConcurrentHashMap<>();
    private volatile boolean stop;
    private volatile Throwable failure;

    private void count(String event) {
        events.computeIfAbsent(event, e -> new LongAdder()).increment();
    }

    private static final class ClientGone extends IOException {
        private static final long serialVersionUID = 1L;
    }

    private static final class NativeFailure extends Error {
        private static final long serialVersionUID = 1L;

        NativeFailure() {
            super(null, null, false, false);
        }
    }

    /** One request / response pair with the native side that serves it. */
    private final class Exchange implements VesperaDirectBufferPool.DirectDispatcher, DirectStash.Ops {
        private final Random rnd;
        private final String path;
        private final byte[] requestBody;
        private final byte[] expectedRequest;
        final byte[] responseBody;
        private final byte[] responseWire;
        private final boolean stashes;
        private long stashed;

        Exchange(Random rnd) {
            this.rnd = rnd;
            path = "/r/" + Long.toHexString(rnd.nextLong());
            requestBody = body(rnd, 40_000);
            responseBody = body(rnd, 70_000);
            expectedRequest = VesperaBridge.encodeRequest("POST", path, "", Map.of("x-of", path), requestBody);
            responseWire = ServletProxyFakes.wire("\"x-of\":\"" + path + "\"", responseBody);
            stashes = rnd.nextBoolean();
        }

        /** Mostly small, now and then beyond the floor buffers. */
        private static byte[] body(Random rnd, int large) {
            byte[] bytes = new byte[rnd.nextInt(rnd.nextInt(6) == 0 ? large : 1500)];
            rnd.nextBytes(bytes);
            return bytes;
        }

        VesperaBridge.HeaderSource headers() {
            return sink -> sink.put("x-of", path);
        }

        /** The request body in two halves with {@code between} around them. */
        VesperaDirectBufferPool.PooledBody source(Runnable between) {
            return new VesperaDirectBufferPool.PooledBody() {
                @Override
                public int length() {
                    return requestBody.length;
                }

                @Override
                public void writeTo(ByteBuffer target, BridgeThreadState state) {
                    between.run();
                    target.put(requestBody, 0, requestBody.length / 2);
                    between.run();
                    target.put(requestBody, requestBody.length / 2, requestBody.length - requestBody.length / 2);
                    between.run();
                }

                @Override
                public byte[] toBytes() {
                    return requestBody;
                }
            };
        }

        @Override
        public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
            throw new AssertionError("the pooled dispatch passes its state");
        }

        @Override
        public int dispatch(BridgeThreadState state, ByteBuffer in, int inLen, ByteBuffer out) {
            requireAddress(state.requestAddress(in), in);
            requireAddress(state.responseAddress(out), out);
            byte[] sent = new byte[inLen];
            in.get(0, sent);
            require(Arrays.equals(expectedRequest, sent), "the request that reached the native side");
            jitter(rnd);
            if (rnd.nextInt(40) == 0) {
                count("native failure");
                throw new NativeFailure();
            }
            require(Arrays.equals(expectedRequest, bytes(in, inLen)), "the request while the native call runs");
            if (responseWire.length <= out.capacity()) {
                out.put(0, responseWire);
                return responseWire.length;
            }
            stashed = stashes ? 1 + rnd.nextInt(Integer.MAX_VALUE) : 0;
            out.putLong(0, stashed).put(8, (byte) DirectStash.FLAG_EXACT);
            return -responseWire.length;
        }

        @Override
        public int fetch(long token, ByteBuffer out) {
            throw new AssertionError("the pooled fetch passes its state");
        }

        @Override
        public int fetch(BridgeThreadState state, long token, ByteBuffer out) {
            count("stash fetch");
            requireAddress(state.responseAddress(out), out);
            require(token == stashed, "the token of this response");
            out.put(0, responseWire);
            return responseWire.length;
        }

        @Override
        public void stream(long token, Consumer<byte[]> header, OutputStream out) {
            throw new AssertionError("nothing here exceeds the pool cap");
        }

        @Override
        public void discard(long token) {
            throw new AssertionError("every fetch succeeds");
        }
    }

    private static byte[] bytes(ByteBuffer from, int length) {
        byte[] out = new byte[length];
        from.get(0, out);
        return out;
    }

    private static long address(ByteBuffer buffer) {
        return (long) System.identityHashCode(buffer) << 32 | buffer.capacity();
    }

    private static void requireAddress(long handedOut, ByteBuffer buffer) {
        require(handedOut == address(buffer), "the cached native address");
    }

    private static void require(boolean condition, String what) {
        if (!condition) {
            throw new AssertionError(what);
        }
    }

    /** Spins, seldom long enough for a whole sweep; no timed park (a millisecond and more on some systems). */
    private static void jitter(Random rnd) {
        for (int i = rnd.nextInt(rnd.nextInt(16) == 0 ? 4_000 : 60); i > 0; i--) {
            Thread.onSpinWait();
        }
        if (rnd.nextInt(64) == 0) {
            Thread.yield();
        }
    }

    /** The client side of one exchange; {@code hook} runs in every call of the proxy. */
    private final class Client extends HttpServletResponseWrapper {
        final ByteArrayOutputStream received = new ByteArrayOutputStream();
        final Map<String, String> headers = new HashMap<>();
        private final Runnable hook;
        /** Bytes after which the client is gone, {@code -1}: never. */
        final int goneAfter;

        Client(Runnable hook, int goneAfter) {
            super(new ServletProxyFakes.Response());
            this.hook = hook;
            this.goneAfter = goneAfter;
        }

        @Override
        public void setStatus(int sc) {
            hook.run();
        }

        @Override
        public void addHeader(String name, String value) {
            headers.put(name, value);
            hook.run();
        }

        @Override
        public ServletOutputStream getOutputStream() {
            hook.run();
            return new ServletOutputStream() {
                @Override
                public boolean isReady() {
                    return true;
                }

                @Override
                public void setWriteListener(WriteListener listener) {
                    throw new UnsupportedOperationException();
                }

                @Override
                public void write(int b) {
                    throw new UnsupportedOperationException();
                }

                @Override
                public void write(byte[] b, int off, int len) throws IOException {
                    if (goneAfter >= 0 && received.size() + len > goneAfter) {
                        throw new ClientGone();
                    }
                    received.write(b, off, len);
                    require(received.size() <= 70_000, "the proxy stops writing");
                    hook.run();
                }
            };
        }
    }

    /** A request thread: one proxied request after another, with dispatches nested inside. */
    private final class Requests extends Thread {
        private final Random rnd;
        volatile BridgeThreadState state;

        Requests(int seed) {
            super("pooled-stress-" + seed);
            rnd = new Random(WireJsonOracle.SEED + seed);
        }

        @Override
        public void run() {
            try {
                BridgeThreadState own = BridgeThreadState.current();
                own.addressResolver = PooledBufferStressTest::address;
                state = own;
                while (!stop) {
                    proxied(0);
                }
            } catch (Throwable t) {
                failure = t;
                stop = true;
            } finally {
                BridgeThreadState.clear();
            }
        }

        private void proxied(int depth) {
            Exchange exchange = new Exchange(rnd);
            count(depth == 0 ? "proxied" : "proxied inside another");
            Client client = new Client(() -> {
                jitter(rnd);
                if (rnd.nextInt(12) == 0) {
                    nested(depth);
                }
            }, rnd.nextInt(10) == 0 ? rnd.nextInt(exchange.responseBody.length + 1) : -1);
            try {
                dispatcher(exchange).dispatch(client, null, "POST", exchange.path, "", exchange.headers(), null,
                        exchange.source(() -> {
                            if (rnd.nextInt(12) == 0) {
                                nested(depth);
                            }
                        }), false, null);
                require(exchange.path.equals(client.headers.get("x-of")), "the response's header");
                require(Arrays.equals(exchange.responseBody, client.received.toByteArray()), "the response's body");
            } catch (ClientGone gone) {
                count("client gone");
                require(client.goneAfter >= 0, "only a client that goes away");
                byte[] received = client.received.toByteArray();
                require(Arrays.equals(received, 0, received.length, exchange.responseBody, 0, received.length),
                        "what the client got before it went away");
            } catch (NativeFailure failed) {
                require(client.received.size() == 0, "nothing was written");
            } catch (IOException impossible) {
                throw new AssertionError(impossible);
            }
        }

        /** What user code in the proxy's way does: a dispatch of its own, or a request the proxy serves. */
        private void nested(int depth) {
            if (depth < 2 && rnd.nextBoolean()) {
                proxied(depth + 1);
            } else {
                api(depth + 1);
            }
        }

        /** A dispatch from user code: the response is read to its end, with other dispatches' code in between. */
        private void api(int depth) {
            Exchange exchange = new Exchange(rnd);
            count("dispatch from user code");
            BridgeThreadState used = BridgeThreadState.current().forNewDispatch();
            try {
                ByteBuffer response = VesperaDirectBufferPool.dispatchProxyPooled(
                        used, null, "POST", exchange.path, "",
                        exchange.headers(), exchange.requestBody, true, false, wire -> {
                            throw new AssertionError("no heap fallback");
                        }, exchange, exchange, true);
                used.delivering = true; // as the proxy says that it still reads
                jitter(rnd);
                require(Arrays.equals(exchange.responseWire, bytes(response, response.limit())), "its own response");
                if (depth < 3 && rnd.nextInt(4) == 0) {
                    api(depth + 1);
                    require(Arrays.equals(exchange.responseWire, bytes(response, response.limit())),
                            "its own response after another dispatch");
                }
            } catch (NativeFailure expected) {
                // Nothing to read.
            } finally {
                used.delivering = false;
            }
        }

        private DirectModeDispatcher dispatcher(Exchange exchange) {
            return new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
                @Override
                public ByteBuffer dispatch(String app, String method, String path, String query,
                        VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                    throw new AssertionError("the proxy passes its state");
                }

                @Override
                public ByteBuffer dispatch(BridgeThreadState proxyState, String app, String method, String path,
                        String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                        boolean retry, boolean virtual) {
                    // Retry on overflow: this native side may be asked twice when it has no stash.
                    return VesperaDirectBufferPool.dispatchProxyPooled(proxyState, app, method, path, query, headers,
                            null, body, true, false, wire -> {
                                throw new AssertionError("no heap fallback");
                            }, exchange, exchange, true);
                }
            });
        }
    }

    @Test
    void everyByteArrivesWhateverElseUsesTheBuffers() throws Exception {
        List<Requests> threads = new ArrayList<>();
        for (int i = 0; i < 3; i++) {
            threads.add(new Requests(i));
        }
        threads.forEach(Thread::start);
        Random rnd = new Random(1);
        long start = System.nanoTime();
        while (!stop) {
            if (rnd.nextInt(16) == 0) {
                // Everything registered, the states of nested dispatches included (VesperaBridge.shutdown).
                if (DirectIdleSweep.pass(System.nanoTime(), true) > 0) {
                    count("drained");
                }
            }
            for (Requests thread : threads) {
                BridgeThreadState state = thread.state;
                long stamp = state == null ? 0 : state.parkedStampForSweep();
                if (stamp > 0 && state.releaseIfParked(stamp) > 0) {
                    count("swept");
                }
            }
            jitter(rnd);
            long elapsed = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - start);
            if (elapsed > MILLIS && events.size() == (DirectIdleSweep.ENABLED ? 8 : 6) || elapsed > MILLIS + 20_000) {
                stop = true;
            }
        }
        for (Requests thread : threads) {
            thread.join(TimeUnit.SECONDS.toMillis(20));
            assertTrue(!thread.isAlive(), "ends");
        }
        if (failure != null) {
            throw new AssertionError("after " + events, failure);
        }
        assertTrue(events.size() >= (DirectIdleSweep.ENABLED ? 8 : 6), "all of it happened: " + events);
        if (Long.getLong("vespera.stress.millis") != null) {
            System.out.println("PooledBufferStressTest: " + events);
        }
    }
}
