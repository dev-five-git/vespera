package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.VesperaClientEncodingParityTest.Recording;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;

/** {@link VesperaRequest#sendAsync} over a fake {@link VesperaClient.Transport}. */
class VesperaClientAsyncTest {

    private static byte[] wire(int status, String body) {
        return VesperaClientTest.responseWire(status, "{\"content-type\":\"text/plain\"}", null, body);
    }

    /**
     * A saturated bounded pool rejects the decode task AFTER the Rust handler
     * ran: the future must still complete with that response (the side effects
     * happened), decoded on the completing thread.
     */
    @Test
    void aRejectingExecutorNeverDropsAnExecutedResponse() throws Exception {
        ThreadPoolExecutor pool = new ThreadPoolExecutor(1, 1, 0, TimeUnit.SECONDS, new ArrayBlockingQueue<>(1));
        CountDownLatch release = new CountDownLatch(1);
        try {
            // One running + one queued task: the pool (AbortPolicy) rejects the next.
            for (int i = 0; i < 2; i++) {
                pool.execute(() -> {
                    try {
                        release.await();
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                    }
                });
            }
            assertThrows(RejectedExecutionException.class, () -> pool.execute(() -> { }));

            Recording pending = new Recording();
            pending.async = new CompletableFuture<>();
            CompletableFuture<VesperaResponse> out =
                    new VesperaClient(pending, null).post("/orders").json("{}").sendAsync(pool);
            assertFalse(out.isDone());
            Thread completer = Thread.currentThread();
            AtomicInteger continuationThread = new AtomicInteger();
            out.thenRun(() -> continuationThread.set(Thread.currentThread() == completer ? 1 : 2));
            // The native completion: the handler ran and answered 201.
            pending.async.complete(wire(201, "created"));
            // Before this thread waits on the future: a thread that returns from
            // get() helps run the dependents still stacked on it
            // (CompletableFuture.postComplete), which would put the continuation
            // on this thread although the decode ran elsewhere. A Rust worker
            // never waits on the future it completes.
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (continuationThread.get() == 0 && System.nanoTime() < deadline) {
                Thread.onSpinWait();
            }
            assertEquals(2, continuationThread.get(),
                    "decoded on the default executor: dependents stay off the completing (Rust worker) thread");
            assertEquals(201, out.get(5, TimeUnit.SECONDS).status());
            assertEquals("created", out.get().bodyString());

            // The response already there when sendAsync is called: same rule.
            Recording ready = new Recording();
            VesperaResponse inline = new VesperaClient(ready, null).get("/e").sendAsync(pool).get(5, TimeUnit.SECONDS);
            assertEquals(200, inline.status());
        } finally {
            release.countDown();
            pool.shutdownNow();
        }
    }

    /** Any failure of {@code Executor.execute} keeps the response; a malformed one still fails the future. */
    @Test
    void aThrowingExecutorDecodesInlineAndKeepsDecodeFailures() {
        Recording ok = new Recording();
        VesperaResponse response = new VesperaClient(ok, null).get("/e").sendAsync(task -> {
            throw new IllegalStateException("executor is shut down");
        }).join();
        assertEquals(200, response.status());

        Recording malformed = new Recording();
        malformed.async = CompletableFuture.completedFuture(new byte[] {0, 0});
        ExecutionException bad = assertThrows(ExecutionException.class,
                () -> new VesperaClient(malformed, null).get("/m").sendAsync(task -> {
                    throw new RejectedExecutionException("full");
                }).get());
        assertInstanceOf(VesperaClientException.class, bad.getCause());
    }

    /** An executor that runs the task AND throws must not decode (or complete) twice. */
    @Test
    void anExecutorThatRanTheTaskAndThrewCompletesOnce() throws Exception {
        Recording t = new Recording();
        AtomicInteger completions = new AtomicInteger();
        CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/e").sendAsync(task -> {
            task.run();
            throw new RejectedExecutionException("after running");
        });
        out.thenRun(completions::incrementAndGet);
        VesperaResponse first = out.get();
        assertEquals(200, first.status());
        assertSame(first, out.get());
        assertEquals(1, completions.get());
    }

    // ── Over the bridge's own future (what the native transport returns) ──

    /** A transport handing out {@link AsyncDispatch.ListeningFuture}s linked to a recorded token. */
    private static final class NativeShaped implements VesperaClient.Transport {
        final List<Long> cancelledTokens = new CopyOnWriteArrayList<>();
        AsyncDispatch.ListeningFuture last;
        /** Completed inside dispatchAsync (an inline rejection) when set. */
        byte[] inline;

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            last = new AsyncDispatch.ListeningFuture(cancelledTokens::add);
            if (inline != null) {
                last.complete(inline);
            }
            last.link(inline != null ? 0 : 77);
            return last;
        }

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            throw new UnsupportedOperationException();
        }

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) {
            throw new UnsupportedOperationException();
        }
    }

    @Test
    void theNativeFutureCompletesTheCallersFutureWithoutAStage() throws Exception {
        NativeShaped t = new NativeShaped();
        CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/n").sendAsync();
        assertFalse(out.isDone());
        assertEquals(0, t.last.getNumberOfDependents(), "the future calls its listener itself");
        CompletableFuture<String> body = out.thenApply(VesperaResponse::bodyString);
        // The Tokio worker's complete(): the caller's future is done when it returns.
        assertTrue(t.last.complete(wire(202, "accepted")));
        assertTrue(out.isDone());
        assertEquals(202, out.get().status());
        assertEquals("accepted", body.get());
        assertTrue(t.cancelledTokens.isEmpty(), "a normal completion never cancels");

        // Answered before sendAsync could register (in-flight cap, invalid input).
        NativeShaped rejecting = new NativeShaped();
        rejecting.inline = wire(503, "busy");
        assertEquals(503, new VesperaClient(rejecting, null).get("/n").sendAsync().get().status());

        // On an executor: the decode moves there, the hand-off is still stage-free.
        NativeShaped onExecutor = new NativeShaped();
        List<Runnable> queued = new ArrayList<>();
        CompletableFuture<VesperaResponse> decoded = new VesperaClient(onExecutor, null).get("/n").sendAsync(queued::add);
        assertEquals(0, onExecutor.last.getNumberOfDependents());
        onExecutor.last.complete(wire(200, "later"));
        assertFalse(decoded.isDone());
        queued.get(0).run();
        assertEquals("later", decoded.get().bodyString());

        // A malformed wire fails the caller's future; the native future itself completed normally.
        NativeShaped malformed = new NativeShaped();
        CompletableFuture<VesperaResponse> bad = new VesperaClient(malformed, null).get("/n").sendAsync();
        malformed.last.complete(new byte[] {0, 0});
        assertInstanceOf(VesperaClientException.class, assertThrows(ExecutionException.class, bad::get).getCause());
    }

    @Test
    void failingTheCallersFutureCancelsTheNativeTaskAndReportsTheBareCause() {
        for (String how : List.of("cancel", "completeExceptionally", "orTimeout", "obtrude")) {
            NativeShaped t = new NativeShaped();
            CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/slow").sendAsync();
            switch (how) {
                case "cancel" -> assertTrue(out.cancel(true));
                case "completeExceptionally" -> assertTrue(out.completeExceptionally(new IllegalStateException("x")));
                case "orTimeout" -> assertThrows(ExecutionException.class,
                        () -> out.orTimeout(1, TimeUnit.MILLISECONDS).get(5, TimeUnit.SECONDS));
                default -> out.obtrudeException(new IllegalStateException("y"));
            }
            // orTimeout's Delayer thread publishes the completion before it cancels the source.
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (t.cancelledTokens.isEmpty() && System.nanoTime() < deadline) {
                Thread.onSpinWait();
            }
            assertEquals(List.of(77L), t.cancelledTokens, how + " must reach cancel0 once");
            assertTrue(t.last.isCancelled(), how);
        }

        // A value from outside hides the native result just the same: the
        // handler must not keep its in-flight slot (completeOnTimeout on a hung one).
        for (String how : List.of("complete", "completeOnTimeout", "obtrudeValue")) {
            NativeShaped t = new NativeShaped();
            VesperaResponse fallback = VesperaRequest.decode(wire(200, "fallback"));
            CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/slow").sendAsync();
            switch (how) {
                case "complete" -> assertTrue(out.complete(fallback));
                case "completeOnTimeout" -> assertSame(fallback,
                        out.completeOnTimeout(fallback, 1, TimeUnit.MILLISECONDS).join());
                default -> out.obtrudeValue(fallback);
            }
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (t.cancelledTokens.isEmpty() && System.nanoTime() < deadline) {
                Thread.onSpinWait();
            }
            assertEquals(List.of(77L), t.cancelledTokens, how + " must reach cancel0 once");
            assertSame(fallback, out.join(), how);
        }
        // The decoded native response is not "from outside": no cancel.
        NativeShaped answered = new NativeShaped();
        CompletableFuture<VesperaResponse> normal = new VesperaClient(answered, null).get("/n").sendAsync();
        answered.last.complete(wire(200, "ok"));
        assertEquals("ok", normal.join().bodyString());
        assertFalse(normal.complete(null));
        assertTrue(answered.cancelledTokens.isEmpty());

        // The native future failing on its own (it never does natively): the bare cause, not a wrapper.
        NativeShaped failing = new NativeShaped();
        CompletableFuture<VesperaResponse> out = new VesperaClient(failing, null).get("/f").sendAsync();
        IllegalStateException inner = new IllegalStateException("inner");
        failing.last.completeExceptionally(inner);
        assertSame(inner, assertThrows(ExecutionException.class, out::get).getCause());
    }

    // ── An InputStream body on an executor: what the queued send transmits ──

    /** Records each streamed send: the header-only wire request and the body bytes it pulled. */
    private static final class StreamRecording implements VesperaClient.Transport {
        final List<String> targets = new CopyOnWriteArrayList<>();
        final List<String> bodies = new CopyOnWriteArrayList<>();

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) throws java.io.IOException {
            com.fasterxml.jackson.databind.JsonNode sent = ReactiveTestSupport.header(header);
            targets.add(sent.get("path").asText() + " part=" + sent.path("headers").path("x-part").asText("-")
                    + " app=" + sent.path("app").asText("-"));
            bodies.add(new String(in.readAllBytes(), java.nio.charset.StandardCharsets.US_ASCII));
            return wire(200, "");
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

    private static InputStream ascii(String body) {
        return new java.io.ByteArrayInputStream(body.getBytes(java.nio.charset.StandardCharsets.US_ASCII));
    }

    /**
     * The request {@code sendAsync(executor)} was called on is the request that is sent:
     * a builder changed (or reused for the next part) while the send still waits for a pool
     * thread must not reach into it. A buffered request always behaved that way (it is
     * encoded before the call returns); a streamed one was read when the pool got to it,
     * so both parts went out as the second one.
     */
    @Test
    void aBuilderReusedAfterSendAsyncDoesNotChangeTheQueuedUpload() throws Exception {
        StreamRecording transport = new StreamRecording();
        List<Runnable> queued = new ArrayList<>();
        VesperaRequest upload = new VesperaClient(transport, "files").post("/parts")
                .header("x-part", "1").body(ascii("first"), null);
        CompletableFuture<VesperaResponse> first = upload.sendAsync(queued::add);
        upload.header("x-part", "2").query("last", true).app("other").body(ascii("second"), null);
        CompletableFuture<VesperaResponse> second = upload.sendAsync(queued::add);
        upload.header("x-part", "3").body("not a stream", "text/plain");

        assertEquals(2, queued.size());
        queued.forEach(Runnable::run);

        assertEquals(200, first.get(5, TimeUnit.SECONDS).status());
        assertEquals(200, second.get(5, TimeUnit.SECONDS).status());
        assertEquals(List.of("/parts part=1 app=files", "/parts?last=true part=2 app=other"), transport.targets);
        assertEquals(List.of("first", "second"), transport.bodies);
    }

    /** One stream is sent once, however many sends were queued for it, and a send that never ran did not use it. */
    @Test
    void aStreamQueuedTwiceIsSentOnceAndACancelledSendLeavesItSendable() {
        StreamRecording transport = new StreamRecording();
        List<Runnable> queued = new ArrayList<>();
        VesperaRequest upload = new VesperaClient(transport, null).post("/parts").body(ascii("once"), null);
        assertTrue(upload.sendAsync(queued::add).cancel(false));
        CompletableFuture<VesperaResponse> sent = upload.sendAsync(queued::add);
        CompletableFuture<VesperaResponse> again = upload.sendAsync(queued::add);
        assertThrows(RejectedExecutionException.class, () -> upload.sendAsync(task -> {
            throw new RejectedExecutionException("full");
        }));

        queued.forEach(Runnable::run);

        assertEquals(200, sent.join().status());
        assertEquals(List.of("once"), transport.bodies);
        java.util.concurrent.CompletionException refused =
                assertThrows(java.util.concurrent.CompletionException.class, again::join);
        assertInstanceOf(IllegalStateException.class, refused.getCause());
        assertTrue(refused.getCause().getMessage().contains("already sent"), refused.getCause().getMessage());
    }
}
