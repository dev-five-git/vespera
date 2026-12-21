package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;

/**
 * A Rust panic that escapes the DIRECT dispatch's own guards reaches Java as a
 * {@code RuntimeException} thrown by the native call.  The Java side must
 * report the handler as having run (no blind retry), keep the pooled buffers
 * usable for the next request, and never discard a stash entry it was not
 * given a handle for.
 */
class DirectStashEngineFailureTest {

    private static final byte[] WIRE = "wire-response".getBytes(StandardCharsets.UTF_8);

    /** Records stash calls.  A failed dispatch hands back no handle, so none happen. */
    private static final class RecordingOps implements DirectStash.Ops {
        final List<String> calls = new ArrayList<>();

        @Override
        public int fetch(long token, ByteBuffer out) {
            calls.add("fetch");
            return Integer.MIN_VALUE;
        }

        @Override
        public void stream(long token, Consumer<byte[]> headerConsumer, OutputStream out) {
            calls.add("stream");
        }

        @Override
        public void discard(long token) {
            calls.add("discard");
        }
    }

    /** A dispatcher that fails the way the native symbol does: by throwing. */
    private static VesperaDirectBufferPool.DirectDispatcher throwing(RuntimeException failure) {
        return new VesperaDirectBufferPool.DirectDispatcher() {
            @Override
            public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
                throw failure;
            }
        };
    }

    /** A dispatcher that writes {@code wire} as a complete response. */
    private static VesperaDirectBufferPool.DirectDispatcher answering(byte[] wire) {
        return new VesperaDirectBufferPool.DirectDispatcher() {
            @Override
            public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
                out.clear();
                out.put(wire);
                return wire.length;
            }
        };
    }

    @Test
    void theMappingKeepsTheCauseAndSaysTheHandlerMayHaveRun() {
        RuntimeException panic = new RuntimeException("panic in Rust engine during a DIRECT dispatch");
        VesperaDirectBufferPool.ResponseLostException lost = DirectStash.engineFailure("dispatch", panic);
        assertSame(panic, lost.getCause());
        assertTrue(lost.getMessage().contains("DIRECT dispatch"), lost.getMessage());
        assertTrue(lost.getMessage().contains("handler may have run"), lost.getMessage());
    }

    @Test
    void aMissingNativeSymbolIsStillAnErrorNotAResponseLoss() {
        // Only RuntimeException is mapped; an unlinked symbol keeps its Error type
        // (the controller answers that with 503, see VesperaProxyController).
        assertThrows(UnsatisfiedLinkError.class, () -> DirectStash.resumableAt(0L, 0, 0L, 0));
        assertThrows(UnsatisfiedLinkError.class, () -> DirectStash.fetchAt(1L, 0L, 0));
    }

    @Test
    void aFailedNativeDispatchLeavesThePooledBuffersUsableAndNamesNoStashEntry() throws Exception {
        BridgeThreadState.clear();
        BridgeThreadState state = BridgeThreadState.current();
        RecordingOps ops = new RecordingOps();
        RuntimeException panic = new RuntimeException("panic in Rust engine during a DIRECT dispatch");

        VesperaDirectBufferPool.ResponseLostException lost = assertThrows(
                VesperaDirectBufferPool.ResponseLostException.class,
                () -> VesperaDirectBufferPool.dispatchProxyPooled(
                        state, null, "POST", "/a", null, sink -> { }, new byte[] {1, 2, 3},
                        false, false, request -> WIRE, DirectStashEngineFailureTest.guarded(panic),
                        ops, true));
        assertSame(panic, lost.getCause());
        assertTrue(ops.calls.isEmpty(), "no stash call for a handle-less failure: " + ops.calls);

        // The same thread's next request uses the same pooled buffers and succeeds.
        ByteBuffer response = VesperaDirectBufferPool.dispatchProxyPooled(
                state, null, "POST", "/a", null, sink -> { }, new byte[] {1, 2, 3},
                false, false, request -> WIRE, answering(WIRE), ops, true);
        ByteBuffer view = response.duplicate();
        view.position(0);
        byte[] got = new byte[view.limit()];
        view.get(got);
        assertArrayEquals(WIRE, got);
        assertTrue(ops.calls.isEmpty(), "still no stash call: " + ops.calls);
    }

    /**
     * The pooled seam throws what {@link DirectStash#resumableAt} throws for a
     * native {@code RuntimeException} (the native call itself needs the cdylib;
     * the demo-app E2E covers it).
     */
    private static VesperaDirectBufferPool.DirectDispatcher guarded(RuntimeException failure) {
        return throwing(DirectStash.engineFailure("dispatch", failure));
    }
}
