package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.VesperaClientEncodingParityTest.Recording;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CompletableFuture;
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
            assertTrue(out.isDone(), "decoded inline: the pool rejected the task");
            assertEquals(201, out.get().status());
            assertEquals("created", out.get().bodyString());
            assertEquals(1, continuationThread.get(), "dependents ran on the completing thread");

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
}
