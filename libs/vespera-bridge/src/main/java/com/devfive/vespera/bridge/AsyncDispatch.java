package com.devfive.vespera.bridge;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.nio.ByteOrder;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.function.BiConsumer;
import java.util.function.LongPredicate;

/**
 * Natives and cancellation wiring behind
 * {@link VesperaBridge#dispatchAsync(CompletableFuture, byte[])}.
 *
 * <p>{@link #dispatch0} spawns the dispatch on the shared Tokio runtime and
 * returns a non-zero <em>cancellation token</em> (or {@code 0} when the future
 * was already completed on the calling thread: in-flight cap reached, invalid
 * input, scheduling failure).  {@link #dispatch} then links the future to
 * {@link #cancel0}: when the future completes <strong>exceptionally</strong>
 * &mdash; {@code cancel(..)}, {@code orTimeout(..)}, an external
 * {@code completeExceptionally(..)} &mdash; nobody can observe the native
 * result any more, so the Rust task is aborted: the handler future is dropped
 * at its next poll and its {@code vespera.async.maxInFlight} slot is freed.
 * The native side never completes the future exceptionally (always a wire
 * response), so a normal completion never triggers a cancel; a cancel racing
 * the normal completion is harmless (an unknown token is a no-op).
 */
final class AsyncDispatch {

    private AsyncDispatch() {}

    /** Dispatch {@code wireRequest} and propagate cancellation of {@code future} to Rust. */
    static void dispatch(CompletableFuture<byte[]> future, byte[] wireRequest) {
        long token = dispatch0(future, wireRequest);
        linkCancellation(future, token, AsyncDispatch::cancel0);
    }

    /**
     * Dispatch {@code wireRequest} into a future the bridge creates: a
     * {@link CancellingFuture}, which cancels the native task from its own
     * {@code cancel} / {@code completeExceptionally} instead of a dependent
     * {@code whenComplete} stage (no stage + lambda per dispatch).
     */
    static CompletableFuture<byte[]> dispatch(byte[] wireRequest) {
        CancellingFuture future = new CancellingFuture(AsyncDispatch::cancel0);
        future.link(dispatch0(future, wireRequest));
        return future;
    }

    /**
     * The future of {@link #dispatch(byte[])}: once linked to its native task
     * token, an exceptional completion through {@link #cancel},
     * {@link #completeExceptionally} (which {@code orTimeout} uses) or
     * {@link #obtrudeException} aborts the task. An obtruded exception aborts
     * it even when the future had already completed: the cancel of a finished
     * task (an unknown token) is a no-op natively. {@link #obtrudeValue} does
     * not cancel: like a {@code complete(value)} from outside, it only hides a
     * result that still arrives. Dependent stages are plain
     * {@link CompletableFuture}s.
     */
    static class CancellingFuture extends CompletableFuture<byte[]> {
        private final LongPredicate canceller;
        /** The native task token; {@code 0} until linked, and when nothing was spawned. */
        private volatile long token;

        CancellingFuture(LongPredicate canceller) {
            this.canceller = canceller;
        }

        /** Record the task token; cancels it at once when the future already failed. */
        void link(long nativeToken) {
            if (nativeToken == 0) {
                return;
            }
            token = nativeToken;
            if (isCompletedExceptionally()) {
                // Failed between the native spawn and now: a second cancel of
                // the same token (also via the override) is a harmless no-op.
                canceller.test(nativeToken);
            }
        }

        @Override
        public boolean completeExceptionally(Throwable ex) {
            boolean transitioned = super.completeExceptionally(ex);
            if (transitioned) {
                cancelTask();
            }
            return transitioned;
        }

        @Override
        public boolean cancel(boolean mayInterruptIfRunning) {
            boolean transitioned = super.cancel(mayInterruptIfRunning);
            if (transitioned) {
                cancelTask();
            }
            return transitioned;
        }

        /** Forced failure: no transition to report, so the task is always cancelled. */
        @Override
        public void obtrudeException(Throwable ex) {
            super.obtrudeException(ex);
            cancelTask();
        }

        private void cancelTask() {
            long t = token;
            if (t != 0) {
                canceller.test(t);
            }
        }
    }

    /**
     * {@link #dispatch(byte[])} for a caller that wants its outcome through
     * {@link ListeningFuture#onComplete} (the programmatic client).
     */
    static ListeningFuture dispatchListening(byte[] wireRequest) {
        ListeningFuture future = new ListeningFuture(AsyncDispatch::cancel0);
        future.link(dispatch0(future, wireRequest));
        return future;
    }

    /**
     * {@link #dispatchListening} for an event loop, which polls the handler once itself: the future is
     * already complete when that was enough, without another thread. A handler that waits goes on on a
     * Tokio worker, as after {@link #dispatchListening}.
     */
    static ListeningFuture dispatchOnEventLoop(byte[] wireRequest) {
        ListeningFuture future = new ListeningFuture(AsyncDispatch::cancel0);
        byte[] answer = dispatchOnEventLoop0(future, wireRequest);
        if (answer.length == Long.BYTES) {
            future.link((long) TOKEN.get(answer, 0));
        } else {
            future.complete(answer);
        }
        return future;
    }

    /** Reads the token {@link #dispatchOnEventLoop0} may answer. */
    private static final VarHandle TOKEN =
            MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.BIG_ENDIAN);

    /**
     * A {@link CancellingFuture} that hands its outcome to ONE listener itself,
     * in place of a dependent {@code whenComplete} stage (a stage future and a
     * completion node per dispatch). The listener is called exactly once, with
     * what {@code whenComplete} would pass (a failure possibly wrapped in a
     * {@link CompletionException}): on the thread that completes the future
     * (the Tokio worker's {@code complete}, or whoever cancels / fails it), or
     * inside {@link #onComplete} when the future is already done. Dependent
     * stages attached the usual way still work.
     */
    static final class ListeningFuture extends CancellingFuture {
        private static final VarHandle LISTENER;
        /** In {@link #listener} once the listener was called: it is never called again. */
        private static final Object TOLD = new Object();

        static {
            try {
                LISTENER = MethodHandles.lookup().findVarHandle(ListeningFuture.class, "listener", Object.class);
            } catch (ReflectiveOperationException impossible) {
                throw new ExceptionInInitializerError(impossible);
            }
        }

        /** {@code null}, then the {@link BiConsumer}, then {@link #TOLD}. */
        @SuppressWarnings("unused") // written through LISTENER
        private volatile Object listener;

        ListeningFuture(LongPredicate canceller) {
            super(canceller);
        }

        /**
         * Register the listener (at most one).
         *
         * @throws IllegalStateException when one was registered before
         */
        void onComplete(BiConsumer<? super byte[], ? super Throwable> callback) {
            if (!LISTENER.compareAndSet(this, null, callback)) {
                throw new IllegalStateException("this future already has its listener");
            }
            // Completed before the listener was visible to the completing thread: tell it here.
            if (isDone()) {
                tell();
            }
        }

        /** Call the listener unless it was called (or is not registered yet: onComplete then does). */
        private void tell() {
            Object registered = listener;
            if (registered == null || registered == TOLD || !LISTENER.compareAndSet(this, registered, TOLD)) {
                return;
            }
            @SuppressWarnings("unchecked")
            BiConsumer<? super byte[], ? super Throwable> callback =
                    (BiConsumer<? super byte[], ? super Throwable>) registered;
            byte[] value;
            try {
                value = join();
            } catch (CompletionException | CancellationException failure) {
                callback.accept(null, failure);
                return;
            }
            callback.accept(value, null);
        }

        /** The native side completes the future through this method (a virtual JNI call). */
        @Override
        public boolean complete(byte[] value) {
            boolean transitioned = super.complete(value);
            if (transitioned) {
                tell();
            }
            return transitioned;
        }

        @Override
        public boolean completeExceptionally(Throwable ex) {
            boolean transitioned = super.completeExceptionally(ex);
            if (transitioned) {
                tell();
            }
            return transitioned;
        }

        @Override
        public boolean cancel(boolean mayInterruptIfRunning) {
            boolean transitioned = super.cancel(mayInterruptIfRunning);
            if (transitioned) {
                tell();
            }
            return transitioned;
        }

        @Override
        public void obtrudeValue(byte[] value) {
            super.obtrudeValue(value);
            tell();
        }

        @Override
        public void obtrudeException(Throwable ex) {
            super.obtrudeException(ex);
            tell();
        }
    }

    /**
     * Abort native task {@code token} via {@code canceller} once {@code future}
     * completes exceptionally (also when that already happened between the
     * native spawn and this call).  No-op for token {@code 0} (nothing was
     * spawned) or a normally completed future (the native result arrived).
     */
    static void linkCancellation(CompletableFuture<?> future, long token, LongPredicate canceller) {
        if (token == 0) {
            return;
        }
        if (future.isDone()) {
            // Fast path, no dependent stage: the common sub-microsecond
            // completion lands here.
            if (future.isCompletedExceptionally()) {
                canceller.test(token);
            }
            return;
        }
        // Runs inline on whichever thread completes the future: the Tokio
        // worker on a normal completion (just the null check), or the
        // cancelling thread (one short native call).
        future.whenComplete((ignored, failure) -> {
            if (failure != null) {
                canceller.test(token);
            }
        });
    }

    /**
     * Spawn the async dispatch; completes {@code future} from a Tokio worker.
     *
     * @return cancellation token, or {@code 0} when {@code future} was already
     *         completed on the calling thread
     */
    private static native long dispatch0(CompletableFuture<byte[]> future, byte[] wireRequest);

    /**
     * Abort the async dispatch registered under {@code token}.
     *
     * @return {@code true} when a live dispatch was cancelled, {@code false}
     *         when it had already finished (or the token is unknown)
     */
    static native boolean cancel0(long token);

    /**
     * Poll the dispatch once on the calling thread; when it is still pending,
     * hand it to a Tokio worker that completes {@code future} (see
     * {@link ParkingDispatch}).
     *
     * @return the wire response when the dispatch finished on this thread
     *         ({@code future} untouched), or {@code null} when {@code future}
     *         will be completed
     */
    static native byte[] dispatchPollFirst0(CompletableFuture<byte[]> future, byte[] wireRequest);

    /**
     * {@link #dispatchPollFirst0} for an event loop: it never blocks, not even without memory for the
     * hand-over; a dispatch that waits can be cancelled; and nothing is polled while this thread is inside
     * another dispatch (a Rust handler that called Java, which dispatches again).
     *
     * @return the wire response when the dispatch finished on this thread ({@code future} untouched), or
     *         the eight bytes of its cancellation token, big-endian, when {@code future} will be completed
     *         (every wire response is longer)
     */
    static native byte[] dispatchOnEventLoop0(CompletableFuture<byte[]> future, byte[] wireRequest);
}
