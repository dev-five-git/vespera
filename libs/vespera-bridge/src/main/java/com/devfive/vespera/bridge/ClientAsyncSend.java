package com.devfive.vespera.bridge;

import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.Executor;
import java.util.function.BiConsumer;
import org.jspecify.annotations.Nullable;

/**
 * The caller's future of {@link VesperaRequest#sendAsync()} /
 * {@link VesperaRequest#sendAsync(Executor)} as ONE object (instead of a decode
 * stage, a relay stage and two completion nodes): it is the completion callback
 * of the native future {@code raw}, decodes the wire response (inline, or on
 * {@code executor}), and completes with it or with the bare failure.
 *
 * <p><strong>What runs on the completing thread</strong> (a Rust runtime
 * worker, for a response that was not ready yet). Without an executor: the
 * decode and every non-async dependent stage of this future. The decode reads
 * the wire header only (status, headers, metadata and, for a {@code 422}, the
 * hoisted validation errors, which the native side bounds at 64 KiB plus one
 * body frame); the body is a view of the same array, never copied or
 * charset-decoded here, so the cost does not grow with the response body.
 * With an executor: one {@code execute} call. When that executor refuses the
 * task, it goes to {@link CompletableFuture#defaultExecutor()} (the common
 * pool), so the worker still only hands it over; the decode and the dependent
 * stages run on the worker only if that executor refuses as well. An executor
 * that runs tasks on the submitting thread ({@code Runnable::run}, a
 * {@code CallerRunsPolicy} pool under saturation) runs them on the worker by
 * its own choice.
 *
 * <p>The bridge's own native future ({@link AsyncDispatch.ListeningFuture})
 * calls it directly; any other future (a test transport) through one
 * {@code whenComplete} stage.
 *
 * <p>Once it is completed from outside — exceptionally (cancelled,
 * {@code orTimeout}, {@code completeExceptionally}, {@code obtrudeException})
 * or with a value ({@code completeOnTimeout}, {@code complete},
 * {@code obtrudeValue}) — it cancels {@code raw}, which aborts the native
 * dispatch ({@code cancel0}) and frees its {@code vespera.async.maxInFlight}
 * slot; a no-op once {@code raw} is done. ({@code completeAsync} completes
 * through JDK internals no subclass sees: a dispatch hidden that way runs to
 * its end.) Dependent stages are plain {@link CompletableFuture}s.
 */
final class ClientAsyncSend extends CompletableFuture<VesperaResponse>
        implements BiConsumer<byte[], Throwable>, Runnable {

    private final CompletableFuture<byte[]> raw;
    private final @Nullable Executor executor;
    /** The wire response handed to {@link #executor} for decoding. */
    private volatile byte @Nullable [] wire;

    ClientAsyncSend(CompletableFuture<byte[]> raw, @Nullable Executor executor) {
        this.raw = raw;
        this.executor = executor;
    }

    ClientAsyncSend start() {
        if (!raw.isDone()) {
            if (raw instanceof AsyncDispatch.ListeningFuture listening) {
                listening.onComplete(this);
            } else {
                raw.whenComplete(this);
            }
            return this;
        }
        // Already answered (inline rejection, failed encode, fast handler): no stage to
        // register; join() reports what whenComplete would pass (accept() unwraps it).
        byte[] value;
        try {
            value = raw.join();
        } catch (CompletionException | CancellationException failure) {
            accept(null, failure);
            return this;
        }
        accept(value, null);
        return this;
    }

    /** {@code raw} completed (on a Tokio worker, or inline when it already was). */
    @Override
    public void accept(byte @Nullable [] value, @Nullable Throwable failure) {
        if (failure != null) {
            super.completeExceptionally(failure instanceof CompletionException
                    && failure.getCause() != null ? failure.getCause() : failure);
            return;
        }
        if (executor == null || value == null) {
            decodeInto(value);
            return;
        }
        wire = value;
        try {
            executor.execute(this);
            return;
        } catch (Throwable rejected) {
            // e.g. RejectedExecutionException (a saturated bounded pool). The
            // handler RAN, so its response is never dropped; see below.
        }
        if (wire == null) {
            // The executor ran the task and then threw: already decoded.
            return;
        }
        // This thread is usually a Rust runtime worker, and completing the
        // future here would run the caller's dependent stages on it, the very
        // thing the executor was given to avoid, at the moment the application
        // is overloaded. Hand the task to the JDK's default asynchronous
        // executor instead; only when that refuses too is the response decoded
        // on this thread.
        try {
            defaultExecutor().execute(this);
        } catch (Throwable alsoRejected) {
            wire = null;
            decodeInto(value);
        }
    }

    /** The decode on {@link #executor}. */
    @Override
    public void run() {
        byte[] w = wire;
        if (w == null) { // not handed over (only accept() schedules this)
            return;
        }
        wire = null;
        decodeInto(w);
    }

    private void decodeInto(byte @Nullable [] w) {
        VesperaResponse response;
        try {
            response = VesperaRequest.decode(w);
        } catch (Throwable decodeFailure) {
            super.completeExceptionally(decodeFailure);
            return;
        }
        super.complete(response);
    }

    /**
     * A value from outside ({@code completeOnTimeout}, a caller's own
     * {@code complete}): nobody will read the native result any more, so the
     * dispatch is cancelled like on a failure. The decode completes through
     * {@code super.complete}, never through here.
     */
    @Override
    public boolean complete(VesperaResponse value) {
        boolean transitioned = super.complete(value);
        if (transitioned) {
            raw.cancel(false);
        }
        return transitioned;
    }

    @Override
    public void obtrudeValue(VesperaResponse value) {
        super.obtrudeValue(value);
        raw.cancel(false);
    }

    @Override
    public boolean completeExceptionally(Throwable ex) {
        boolean transitioned = super.completeExceptionally(ex);
        if (transitioned) {
            raw.cancel(false);
        }
        return transitioned;
    }

    @Override
    public boolean cancel(boolean mayInterruptIfRunning) {
        boolean cancelled = super.cancel(mayInterruptIfRunning);
        if (cancelled) {
            raw.cancel(false);
        }
        return cancelled;
    }

    @Override
    public void obtrudeException(Throwable ex) {
        super.obtrudeException(ex);
        raw.cancel(false);
    }

    /** Dependent stages are plain futures, not further {@code ClientAsyncSend}s. */
    @Override
    public <U> CompletableFuture<U> newIncompleteFuture() {
        return new CompletableFuture<>();
    }

    /**
     * The caller's future of a send that blocks on an executor: a fresh stage
     * that completes with {@code decoded}'s value, or exceptionally with the
     * bare cause (a dependent stage would wrap it in a
     * {@link CompletionException}). Once it completes exceptionally (cancelled,
     * timed out, or failed) both sources are cancelled. A no-op when
     * {@code raw} is already done (the response arrived, or the failure came
     * from it).
     */
    static <T> CompletableFuture<T> propagateCancellation(
            CompletableFuture<?> raw, CompletableFuture<T> decoded) {
        CompletableFuture<T> out = new CompletableFuture<>();
        decoded.whenComplete((value, failure) -> {
            if (failure == null) {
                out.complete(value);
            } else {
                out.completeExceptionally(failure instanceof CompletionException
                        && failure.getCause() != null ? failure.getCause() : failure);
            }
        });
        out.whenComplete((ignored, failure) -> {
            if (failure != null) {
                raw.cancel(false);
                decoded.cancel(false);
            }
        });
        return out;
    }
}
