package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.LongPredicate;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.springframework.web.server.ResponseStatusException;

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

    // ── ListeningFuture: the outcome goes to one listener, without a stage ──

    private static final class Told implements java.util.function.BiConsumer<byte[], Throwable> {
        final List<Object> calls = new CopyOnWriteArrayList<>();

        @Override
        public void accept(byte[] value, Throwable failure) {
            calls.add(failure != null ? failure : value);
        }
    }

    @Test
    void theListenerIsToldEveryOutcomeExactlyOnce() {
        byte[] wire = {1, 2, 3};

        // Completed after the listener registered (the native shape): told inside complete().
        AsyncDispatch.ListeningFuture pending = new AsyncDispatch.ListeningFuture(canceller);
        Told told = new Told();
        pending.link(TOKEN);
        pending.onComplete(told);
        assertEquals(0, pending.getNumberOfDependents(), "no whenComplete stage");
        assertTrue(told.calls.isEmpty());
        assertTrue(pending.complete(wire));
        assertEquals(List.of(wire), told.calls);
        // Nothing afterwards reaches it again.
        assertFalse(pending.complete(new byte[0]));
        assertFalse(pending.completeExceptionally(new IllegalStateException()));
        assertFalse(pending.cancel(true));
        pending.obtrudeValue(new byte[] {9});
        pending.obtrudeException(new IllegalStateException("late"));
        assertEquals(List.of(wire), told.calls);
        assertThrows(IllegalStateException.class, () -> pending.onComplete(new Told()));

        // Completed before the listener registered (an inline rejection): told inside onComplete().
        AsyncDispatch.ListeningFuture done = new AsyncDispatch.ListeningFuture(canceller);
        done.complete(wire);
        Told late = new Told();
        done.onComplete(late);
        assertEquals(List.of(wire), late.calls);

        // Failures arrive as whenComplete would pass them, and still cancel the task.
        cancelled.clear();
        IllegalStateException boom = new IllegalStateException("boom");
        AsyncDispatch.ListeningFuture failed = new AsyncDispatch.ListeningFuture(canceller);
        Told failure = new Told();
        failed.link(TOKEN + 1);
        failed.onComplete(failure);
        assertTrue(failed.completeExceptionally(boom));
        assertEquals(1, failure.calls.size());
        assertSame(boom, ((java.util.concurrent.CompletionException) failure.calls.get(0)).getCause());
        assertEquals(List.of(TOKEN + 1), cancelled);

        AsyncDispatch.ListeningFuture cancelledFuture = new AsyncDispatch.ListeningFuture(canceller);
        Told cancellation = new Told();
        cancelledFuture.link(TOKEN + 2);
        cancelledFuture.onComplete(cancellation);
        assertTrue(cancelledFuture.cancel(false));
        assertEquals(1, cancellation.calls.size());
        assertTrue(cancellation.calls.get(0) instanceof java.util.concurrent.CancellationException);
        assertEquals(List.of(TOKEN + 1, TOKEN + 2), cancelled);

        AsyncDispatch.ListeningFuture obtruded = new AsyncDispatch.ListeningFuture(canceller);
        Told forced = new Told();
        obtruded.link(TOKEN + 3);
        obtruded.onComplete(forced);
        obtruded.obtrudeException(boom);
        assertEquals(1, forced.calls.size());
        assertEquals(List.of(TOKEN + 1, TOKEN + 2, TOKEN + 3), cancelled);

        AsyncDispatch.ListeningFuture value = new AsyncDispatch.ListeningFuture(canceller);
        Told valued = new Told();
        value.onComplete(valued);
        value.obtrudeValue(wire);
        assertEquals(List.of(wire), valued.calls);

        // Ordinary dependent stages still work next to the listener.
        AsyncDispatch.ListeningFuture staged = new AsyncDispatch.ListeningFuture(canceller);
        CompletableFuture<Integer> length = staged.thenApply(bytes -> bytes.length);
        staged.onComplete(new Told());
        staged.complete(wire);
        assertEquals(3, length.join());
    }

    /** A completion racing the registration: one of the two threads tells the listener, never both, never none. */
    @Test
    void aCompletionRacingTheRegistrationTellsTheListenerOnce() throws Exception {
        byte[] wire = {7};
        java.util.concurrent.ExecutorService pool = java.util.concurrent.Executors.newFixedThreadPool(2);
        try {
            for (int i = 0; i < 20_000; i++) {
                AsyncDispatch.ListeningFuture future = new AsyncDispatch.ListeningFuture(canceller);
                java.util.concurrent.atomic.AtomicInteger calls = new java.util.concurrent.atomic.AtomicInteger();
                java.util.concurrent.CyclicBarrier start = new java.util.concurrent.CyclicBarrier(2);
                java.util.concurrent.Future<?> completer = pool.submit(() -> {
                    start.await();
                    return future.complete(wire);
                });
                java.util.concurrent.Future<?> registrar = pool.submit(() -> {
                    start.await();
                    future.onComplete((value, failure) -> calls.incrementAndGet());
                    return null;
                });
                completer.get(10, TimeUnit.SECONDS);
                registrar.get(10, TimeUnit.SECONDS);
                assertEquals(1, calls.get(), "iteration " + i);
            }
        } finally {
            pool.shutdownNow();
        }
    }

    @Test
    void withoutTheNativeLibraryTheSymbolsAreMissing() {
        assertThrows(UnsatisfiedLinkError.class,
                () -> AsyncDispatch.dispatch(new CompletableFuture<>(), new byte[4]));
        assertThrows(UnsatisfiedLinkError.class, () -> AsyncDispatch.cancel0(TOKEN));
        assertThrows(UnsatisfiedLinkError.class, () -> AsyncDispatch.dispatchOnEventLoop(new byte[4]));
        assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaBridge.dispatchAsync(new CompletableFuture<>(), new byte[4]));
    }

    /** The WebFlux proxy answers {@code 503}: a library of another release may lack one symbol only. */
    @Test
    void aSymbolMissingUnderTheReactiveProxyIsNotInitialized() {
        for (Executable dispatch : List.<Executable>of(
                () -> VesperaReactiveProxyHandler.NATIVE.dispatchAsync(new byte[4]),
                () -> VesperaReactiveProxyHandler.NATIVE.dispatchOnEventLoop(new byte[4]))) {
            ResponseStatusException refused = assertThrows(ResponseStatusException.class, dispatch);
            assertEquals(503, refused.getStatusCode().value());
            assertEquals(ProxyErrors.NOT_INITIALIZED, refused.getReason());
            assertInstanceOf(UnsatisfiedLinkError.class, refused.getCause());
        }
    }
}
