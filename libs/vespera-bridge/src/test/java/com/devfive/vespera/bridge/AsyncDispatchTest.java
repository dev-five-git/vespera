package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.LongPredicate;
import org.junit.jupiter.api.Test;

/** Cancellation wiring of {@link AsyncDispatch} (no native library needed). */
class AsyncDispatchTest {

    private static final long TOKEN = 42L;

    private final List<Long> cancelled = new CopyOnWriteArrayList<>();
    private final LongPredicate canceller = token -> cancelled.add(token);

    @Test
    void cancellingTheFutureCancelsTheNativeTask() {
        CompletableFuture<byte[]> future = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(future, TOKEN, canceller);
        assertTrue(cancelled.isEmpty());
        future.cancel(true);
        assertEquals(List.of(TOKEN), cancelled);
        // Cancelling again does not reach native twice.
        future.cancel(true);
        assertEquals(List.of(TOKEN), cancelled);
    }

    @Test
    void anyExceptionalCompletionCancelsTheNativeTask() throws Exception {
        CompletableFuture<byte[]> future = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(future, TOKEN, canceller);
        future.orTimeout(1, TimeUnit.MILLISECONDS);
        assertThrows(Exception.class, future::join);
        // join() can return before the link's callback has run on the
        // orTimeout delayer thread (dependents fire in LIFO order).
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (cancelled.isEmpty() && System.nanoTime() < deadline) {
            Thread.onSpinWait();
        }
        assertEquals(List.of(TOKEN), cancelled);

        CompletableFuture<byte[]> failed = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(failed, TOKEN + 1, canceller);
        failed.completeExceptionally(new TimeoutException("caller gave up"));
        assertEquals(List.of(TOKEN, TOKEN + 1), cancelled);
    }

    @Test
    void normalCompletionNeverCancels() {
        CompletableFuture<byte[]> future = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(future, TOKEN, canceller);
        future.complete(new byte[] {1});
        future.cancel(true); // too late: already completed with the native result
        assertTrue(cancelled.isEmpty(), cancelled.toString());
    }

    @Test
    void zeroTokenLinksNothing() {
        // Token 0 = nothing was spawned: no dependent stage, and a later
        // cancel never reaches native. (A normally completed future is not
        // tested here: it never cancels, with or without the isDone() fast
        // path, so such a case could not fail; the exceptionally completed
        // one is cancelBeforeLinkingStillReachesNative.)
        CompletableFuture<byte[]> notSpawned = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(notSpawned, 0L, canceller);
        assertEquals(0, notSpawned.getNumberOfDependents());
        notSpawned.cancel(true);
        assertTrue(cancelled.isEmpty(), cancelled.toString());
    }

    @Test
    void cancelBeforeLinkingStillReachesNative() {
        // The future may be cancelled between the native spawn and the link.
        CompletableFuture<byte[]> future = new CompletableFuture<>();
        future.cancel(false);
        AsyncDispatch.linkCancellation(future, TOKEN, canceller);
        assertEquals(List.of(TOKEN), cancelled);
    }

    /** {@code obtrudeException} is an exceptional completion too: the bridge's own future cancels its task. */
    @Test
    void obtrudingAnExceptionCancelsTheNativeTask() {
        AsyncDispatch.CancellingFuture pending = new AsyncDispatch.CancellingFuture(canceller);
        pending.link(TOKEN);
        pending.obtrudeException(new IllegalStateException("forced"));
        assertEquals(List.of(TOKEN), cancelled);
        assertTrue(pending.isCompletedExceptionally());

        // Before the link (between the native spawn and link()): cancelled on link.
        AsyncDispatch.CancellingFuture early = new AsyncDispatch.CancellingFuture(canceller);
        early.obtrudeException(new IllegalStateException("forced early"));
        assertEquals(List.of(TOKEN), cancelled, "no token yet");
        early.link(TOKEN + 1);
        assertEquals(List.of(TOKEN, TOKEN + 1), cancelled);

        // Nothing spawned (token 0), or a value obtruded: no cancel.
        AsyncDispatch.CancellingFuture unspawned = new AsyncDispatch.CancellingFuture(canceller);
        unspawned.link(0);
        unspawned.obtrudeException(new IllegalStateException("x"));
        AsyncDispatch.CancellingFuture value = new AsyncDispatch.CancellingFuture(canceller);
        value.link(TOKEN + 2);
        value.obtrudeValue(new byte[0]);
        assertEquals(List.of(TOKEN, TOKEN + 1), cancelled);

        // A caller-supplied future is linked by a dependent stage, which obtrudeException fires.
        CompletableFuture<byte[]> callers = new CompletableFuture<>();
        AsyncDispatch.linkCancellation(callers, TOKEN + 3, canceller);
        callers.obtrudeException(new IllegalStateException("y"));
        assertEquals(List.of(TOKEN, TOKEN + 1, TOKEN + 3), cancelled);
    }

    @Test
    void withoutTheNativeLibraryTheSymbolsAreMissing() {
        assertThrows(UnsatisfiedLinkError.class,
                () -> AsyncDispatch.dispatch(new CompletableFuture<>(), new byte[4]));
        assertThrows(UnsatisfiedLinkError.class, () -> AsyncDispatch.cancel0(TOKEN));
        assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaBridge.dispatchAsync(new CompletableFuture<>(), new byte[4]));
    }
}
