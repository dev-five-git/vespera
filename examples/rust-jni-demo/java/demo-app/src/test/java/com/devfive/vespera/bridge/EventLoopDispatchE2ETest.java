package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/**
 * {@code AsyncDispatch.dispatchOnEventLoop}, the native half of
 * {@code vespera.bridge.reactive-poll-first}, against the real
 * {@code rust_jni_demo} cdylib: a handler that is ready in the first poll is
 * answered by the calling thread, one that waits by a Tokio worker unless it is
 * cancelled before. A plain thread stands in for the event loop.
 */
class EventLoopDispatchE2ETest {

    @BeforeAll
    static void loadNative() {
        VesperaBridge.init("rust_jni_demo");
    }

    private static CompletableFuture<byte[]> dispatch(String method, String path) {
        return AsyncDispatch.dispatchOnEventLoop(
                VesperaBridge.encodeRequest(null, method, path, null, Map.of(), null));
    }

    private static String answer(CompletableFuture<byte[]> dispatched) throws Exception {
        VesperaBridge.DecodedResponse response = VesperaBridge.decodeResponse(dispatched.get(30, TimeUnit.SECONDS));
        return response.status() + " " + new String(response.bodyBytes(), StandardCharsets.UTF_8);
    }

    @Test
    void aReadyHandlerIsAnsweredByTheCallingThread() throws Exception {
        CompletableFuture<byte[]> dispatched = dispatch("GET", "/diag/thread");
        assertTrue(dispatched.isDone(), "answered when the call returns");
        assertEquals("200 host", answer(dispatched));
        assertEquals("200 worker", answer(VesperaBridge.dispatch(
                VesperaBridge.encodeRequest(null, "GET", "/diag/thread", null, Map.of(), null))));
    }

    @Test
    void aHandlerThatWaitsIsAnsweredByAWorker() throws Exception {
        // Long enough that a stalled first poll cannot make the handler ready.
        CompletableFuture<byte[]> dispatched = dispatch("GET", "/diag/sleep/event-loop-waits/2000");
        assertFalse(dispatched.isDone(), "the call does not wait for the timer");
        assertEquals("200 slept", answer(dispatched));
    }

    @Test
    void aHandlerThatWaitsCanBeCancelled() throws Exception {
        String key = "event-loop-cancel-" + System.nanoTime();
        CompletableFuture<byte[]> dispatched = dispatch("GET", "/diag/sleep/" + key + "/30000");
        assertEquals("200 1", answer(dispatch("GET", "/diag/runs/" + key + ":started")), "begun by the first poll");
        assertTrue(dispatched.cancel(false));
        long deadline = System.nanoTime() + Duration.ofSeconds(15).toNanos();
        while (!answer(dispatch("GET", "/diag/runs/" + key + ":dropped")).equals("200 1")) {
            assertTrue(System.nanoTime() < deadline, "the handler goes on");
            Thread.sleep(5);
        }
    }

    @Test
    void failuresAreAnsweredLikeInEveryMode() throws Exception {
        CompletableFuture<byte[]> panicked = dispatch("POST", "/echo/panic");
        assertTrue(panicked.isDone());
        VesperaBridge.DecodedResponse response = VesperaBridge.decodeResponse(panicked.join());
        assertEquals(500, response.status());
        assertEquals("true", response.metadata().get("panicked"), response.metadata().toString());
        CompletableFuture<byte[]> invalid = AsyncDispatch.dispatchOnEventLoop(new byte[] {0, 0, 0, 9, 1});
        assertEquals(400, VesperaBridge.decodeResponse(invalid.join()).status());
    }
}
