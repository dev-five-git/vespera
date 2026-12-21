package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CompletableFuture;

import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;

/**
 * The response of a streamed-body ({@link InputStream}) send is collected in
 * memory by the client itself: the collector is bounded, allocates nothing
 * for a bodyless response, and a stream the handler never read stays usable.
 */
@ExtendWith(NativeConfigReset.class)
class ClientStreamedResponseTest {
    private static final byte[] OK = VesperaClientTest.responseWire(200, "{}", null, "");

    /** How the dispatch ends once the collector refused a write. */
    private enum Ending { UNCHECKED, IO_ABORT, HEADER_ONLY }

    /** Streams {@code chunks} chunks of {@code chunk} bytes, like the native sink. */
    private static final class Streaming implements VesperaClient.Transport {
        final long cap;
        final int chunk;
        final int chunks;
        final Ending ending;
        int written;
        boolean readBody = true;

        Streaming(long cap, int chunk, int chunks, Ending ending) {
            this.cap = cap;
            this.chunk = chunk;
            this.chunks = chunks;
            this.ending = ending;
        }

        @Override
        public long bufferedResponseCap() {
            return cap;
        }

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) throws IOException {
            if (readBody) {
                in.readAllBytes();
            }
            byte[] data = new byte[chunk];
            for (int i = 0; i < chunks; i++) {
                try {
                    out.write(data);
                } catch (RuntimeException refused) {
                    switch (ending) {
                        case UNCHECKED -> throw refused;
                        // What the native side does: the sink's exception is
                        // cleared, and the dispatch aborts (bytes delivered)...
                        case IO_ABORT -> throw new IOException("stream aborted");
                        // ...or returns the header alone (nothing delivered).
                        default -> {
                            return OK;
                        }
                    }
                }
                written++;
            }
            return OK;
        }

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            throw new UnsupportedOperationException();
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            throw new UnsupportedOperationException();
        }
    }

    private static VesperaRequest upload(VesperaClient.Transport transport) {
        return new VesperaClient(transport, null).post("/export")
                .body(new ByteArrayInputStream(new byte[] {1, 2, 3}), null);
    }

    @Test
    void aResponseWithinTheCapIsCollected() {
        Streaming transport = new Streaming(1024, 256, 4, Ending.UNCHECKED);
        VesperaResponse response = upload(transport).send();
        assertEquals(1024, response.bodyBytes().length, "exactly the cap is still allowed");
    }

    @Test
    void aResponseBeyondTheCapFailsTheSendInsteadOfGrowingWithoutBound() {
        for (Ending ending : Ending.values()) {
            // An endless response (an event stream): only the cap ends it.
            Streaming transport = new Streaming(1024, 256, Integer.MAX_VALUE, ending);
            VesperaClientException failure = assertThrows(VesperaClientException.class,
                    () -> upload(transport).send(), ending.name());
            assertTrue(failure.getMessage().contains("buffered-response cap of 1024 bytes"), failure.getMessage());
            assertTrue(failure.getMessage().contains("the handler ran"), failure.getMessage());
            assertEquals(4, transport.written, ending + ": collected up to the cap and no further");
        }
        // The first chunk alone is past the cap.
        Streaming oneChunk = new Streaming(100, 256, 1, Ending.HEADER_ONLY);
        assertThrows(VesperaClientException.class, () -> upload(oneChunk).send());
        assertEquals(0, oneChunk.written);
    }

    @Test
    void zeroMeansUnlimited() {
        Streaming transport = new Streaming(0, 64 * 1024, 40, Ending.UNCHECKED);
        assertEquals(40 * 64 * 1024, upload(transport).send().bodyBytes().length);
    }

    @Test
    void theCollectorOfABodylessResponseAllocatesNoBuffer() throws Exception {
        ClientStreamedBody.ExposedOutput out = new ClientStreamedBody.ExposedOutput(1024);
        assertEquals(0, out.array().length, "nothing until the first chunk");
        out.write(new byte[] {1, 2, 3}, 0, 3);
        out.write(4);
        assertArrayEquals(new byte[] {1, 2, 3, 4}, out.toByteArray());
        assertFalse(out.overflowed);
        assertThrows(java.io.UncheckedIOException.class, () -> out.write(new byte[1021], 0, 1021));
        assertTrue(out.overflowed);
        assertEquals(4, out.size(), "a refused write stores nothing");
    }

    /** Answered up front (401 / 404): the handler never read the body. */
    @Test
    void aStreamTheHandlerNeverReadStaysOpenAndSendable() throws Exception {
        boolean[] closed = {false};
        InputStream body = new ByteArrayInputStream("payload".getBytes(StandardCharsets.UTF_8)) {
            @Override
            public void close() {
                closed[0] = true;
            }
        };
        Streaming transport = new Streaming(0, 1, 0, Ending.UNCHECKED);
        transport.readBody = false;
        VesperaRequest request = new VesperaClient(transport, null).post("/upload").body(body, null);
        assertEquals(200, request.send().status());
        assertFalse(closed[0], "untouched: closing it stays with the caller");
        // e.g. after authenticating: the same request, the same unread stream.
        transport.readBody = true;
        assertEquals(200, request.send().status());
        IllegalStateException again = assertThrows(IllegalStateException.class, request::send);
        assertTrue(again.getMessage().contains("already sent"), again.getMessage());
    }

    @Test
    void theCapFollowsTheNativeBufferedResponseCap() {
        assertEquals(VesperaNativeConfig.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                VesperaNativeConfig.bufferedResponseCap(name -> null), "the native default: 256 MiB");
        assertEquals(1000, VesperaNativeConfig.bufferedResponseCap(
                name -> "VESPERA_MAX_BUFFERED_RESPONSE_BYTES".equals(name) ? " 1000 " : null));
        assertEquals(0, VesperaNativeConfig.bufferedResponseCap(name -> "0"), "0 = unlimited");
        assertEquals(VesperaNativeConfig.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                VesperaNativeConfig.bufferedResponseCap(name -> "64MiB"), "malformed: ignored, as natively");
        String previous = System.getProperty("vespera.limits.maxBufferedResponseBytes");
        try {
            System.setProperty("vespera.limits.maxBufferedResponseBytes", "2048");
            assertEquals(2048, VesperaNativeConfig.bufferedResponseCap(name -> "1000"),
                    "the system property wins over the variable");
            System.setProperty("vespera.limits.maxBufferedResponseBytes", "-1");
            assertEquals(1000, VesperaNativeConfig.bufferedResponseCap(name -> "1000"), "-1 = not configured");
            assertFalse(VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES.explicitlyConfigured(),
                    "an unset value leaves the native default in place: nothing was configured");
            System.setProperty("vespera.limits.maxBufferedResponseBytes", "0");
            assertTrue(VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES.explicitlyConfigured(), "0 = unlimited");
        } finally {
            if (previous == null) {
                System.clearProperty("vespera.limits.maxBufferedResponseBytes");
            } else {
                System.setProperty("vespera.limits.maxBufferedResponseBytes", previous);
            }
        }
    }
}
