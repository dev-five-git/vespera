package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * The bidirectional request-body gate: a producer detached by the Rust
 * dispatch must never read the servlet stream after the dispatch returned,
 * and a read still parked at that moment marks the connection non-reusable.
 */
class GatedRequestInputStreamTest {

    private static ProxyServletResponse proxied(MockHttpServletResponse response) {
        return new ProxyServletResponse(response, null, null);
    }

    /** Counts delegate reads so a post-detach read can be proven absent. */
    private static final class CountingStream extends InputStream {
        final AtomicInteger reads = new AtomicInteger();
        final AtomicBoolean closed = new AtomicBoolean();
        private final ByteArrayInputStream in;

        CountingStream(byte[] data) {
            in = new ByteArrayInputStream(data);
        }

        @Override
        public int read() {
            reads.incrementAndGet();
            return in.read();
        }

        @Override
        public int read(byte[] b, int off, int len) {
            reads.incrementAndGet();
            return in.read(b, off, len);
        }

        @Override
        public int available() {
            return in.available();
        }

        @Override
        public void close() {
            closed.set(true);
        }
    }

    @Test
    void passesReadsThroughUntilDetachedThenReturnsEofWithoutTouchingTheDelegate()
            throws IOException {
        CountingStream servlet = new CountingStream(new byte[] {1, 2, 3, 4});
        GatedRequestInputStream gate = new GatedRequestInputStream(servlet);
        assertEquals(1, gate.read());
        byte[] buf = new byte[2];
        assertEquals(2, gate.read(buf, 0, 2));
        assertArrayEquals(new byte[] {2, 3}, buf);
        assertEquals(0, gate.read(buf, 0, 0));
        assertEquals(1, gate.available());
        assertEquals(2, servlet.reads.get());

        assertFalse(gate.detach(), "no read was in flight");
        assertTrue(gate.isClosed());
        assertEquals(-1, gate.read());
        assertEquals(-1, gate.read(buf, 0, 2));
        assertEquals(0, gate.available());
        assertEquals(2, servlet.reads.get(), "the servlet stream is never read after detach");
        assertFalse(servlet.closed.get(), "detach does not close the servlet stream");
        assertThrows(IndexOutOfBoundsException.class, () -> gate.read(buf, 1, 5));
    }

    @Test
    void closeForwardsToTheDelegateAndGatesLaterReads() throws IOException {
        CountingStream servlet = new CountingStream(new byte[] {9});
        GatedRequestInputStream gate = new GatedRequestInputStream(servlet);
        gate.close();
        assertTrue(servlet.closed.get(), "the native close still unblocks the servlet stream");
        assertEquals(-1, gate.read());
        assertEquals(0, servlet.reads.get());
    }

    @Test
    void detachDuringAParkedReadReportsInFlightAndClosesTheConnection() throws Exception {
        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        InputStream parked = new InputStream() {
            @Override
            public int read() throws IOException {
                entered.countDown();
                try {
                    release.await();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new IOException(e);
                }
                return 'x';
            }
        };
        GatedRequestInputStream gate = new GatedRequestInputStream(parked);
        AtomicReference<Integer> got = new AtomicReference<>();
        Thread producer = new Thread(() -> {
            try {
                got.set(gate.read());
            } catch (IOException e) {
                got.set(Integer.MIN_VALUE);
            }
        });
        producer.start();
        assertTrue(entered.await(10, TimeUnit.SECONDS));

        MockHttpServletResponse uncommitted = new MockHttpServletResponse();
        assertTrue(VesperaProxyController.detachRequestBody(gate, proxied(uncommitted)));
        assertEquals("close", uncommitted.getHeader("Connection"));

        MockHttpServletResponse committed = new MockHttpServletResponse();
        committed.setCommitted(true);
        assertTrue(VesperaProxyController.detachRequestBody(gate, proxied(committed)),
                "best effort once committed");
        assertNull(committed.getHeader("Connection"));

        release.countDown();
        producer.join(10_000);
        assertEquals((int) 'x', got.get(), "the in-flight read finishes on its own");
        assertEquals(-1, gate.read(), "but no later read reaches the servlet stream");

        GatedRequestInputStream drained = new GatedRequestInputStream(InputStream.nullInputStream());
        assertEquals(-1, drained.read(), "the request body is fully drained");
        MockHttpServletResponse idle = new MockHttpServletResponse();
        assertFalse(VesperaProxyController.detachRequestBody(drained, proxied(idle)));
        assertNull(idle.getHeader("Connection"), "a fully drained request keeps keep-alive");
    }

    /**
     * {@code available()} touches the servlet stream like a read does, so a
     * {@link GatedRequestInputStream#detach()} issued while it runs must see
     * the call in flight (and mark the connection non-reusable).
     */
    @Test
    void availableIsCountedAsAnInFlightReadForDetach() throws IOException {
        AtomicReference<GatedRequestInputStream> gateRef = new AtomicReference<>();
        AtomicReference<Boolean> inFlightDuringAvailable = new AtomicReference<>();
        InputStream delegate = new InputStream() {
            @Override
            public int read() {
                return -1;
            }

            @Override
            public int available() {
                inFlightDuringAvailable.set(gateRef.get().detach());
                return 0;
            }
        };
        GatedRequestInputStream gate = new GatedRequestInputStream(delegate);
        gateRef.set(gate);
        gate.available();
        assertEquals(Boolean.TRUE, inFlightDuringAvailable.get(),
                "the delegate's available() was in flight when the gate detached");
    }

    /**
     * A failed body read (a client that aborted its upload) is rethrown unchanged, so the
     * native pull still aborts the request body, and logged at DEBUG once per stream (the
     * native side no longer prints the stack trace to stderr).
     */
    @Test
    void aFailedReadIsRethrownAndLoggedAtDebugOncePerStream() throws Exception {
        java.util.logging.Logger jul = java.util.logging.Logger.getLogger(VesperaBridge.class.getName());
        java.util.logging.Level previousLevel = jul.getLevel();
        java.util.List<java.util.logging.LogRecord> records =
                java.util.Collections.synchronizedList(new java.util.ArrayList<>());
        java.util.logging.Handler capture = new java.util.logging.Handler() {
            @Override
            public void publish(java.util.logging.LogRecord record) {
                records.add(record);
            }

            @Override
            public void flush() {}

            @Override
            public void close() {}
        };
        capture.setLevel(java.util.logging.Level.ALL);
        jul.setLevel(java.util.logging.Level.FINE);
        jul.addHandler(capture);
        try {
            IOException reset = new IOException("connection reset by peer");
            GatedRequestInputStream gate = new GatedRequestInputStream(new InputStream() {
                @Override
                public int read() throws IOException {
                    throw reset;
                }

                @Override
                public int read(byte[] b, int off, int len) throws IOException {
                    throw reset;
                }
            });

            assertSame(reset, assertThrows(IOException.class, () -> gate.read(new byte[8], 0, 8)));
            assertSame(reset, assertThrows(IOException.class, () -> gate.read(new byte[8], 0, 8)));

            java.util.List<java.util.logging.LogRecord> failures = records.stream()
                    .filter(record -> record.getThrown() == reset)
                    .toList();
            assertEquals(1, failures.size(), "logged once per stream");
            assertEquals(java.util.logging.Level.FINE, failures.get(0).getLevel());
            assertFalse(gate.detach(), "no read is left in flight after a failure");
        } finally {
            jul.removeHandler(capture);
            jul.setLevel(previousLevel);
        }
    }
}
