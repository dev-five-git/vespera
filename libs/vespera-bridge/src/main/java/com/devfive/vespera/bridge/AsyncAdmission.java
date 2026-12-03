package com.devfive.vespera.bridge;

import java.util.concurrent.Executor;
import java.util.concurrent.Semaphore;
import java.util.concurrent.ThreadPoolExecutor;

/**
 * Admission for one ASYNC dispatch, taken BEFORE the native handler runs.
 *
 * <p>The response executor rejects a completion once its pool and queue are
 * full. Without a reservation made up front that rejection arrives after the
 * Rust handler already executed (a committed {@code POST} whose {@code 201} is
 * then replaced by a {@code 503}, and a retry repeats the side effect). This
 * gate holds one permit per admitted dispatch, sized to the executor's
 * capacity (maximum pool size + queue capacity), so a refused request is
 * answered {@code 503} without ever reaching Rust. A permit is released once
 * the dispatch settles (answered, timed out, disconnected or cancelled).
 *
 * <p>An executor that is not a bounded {@link ThreadPoolExecutor} has no
 * capacity to reserve; {@link #UNBOUNDED} admits everything and a rejected
 * completion is then built on the completing thread (see
 * {@link AsyncProxyResponses#awaitNative}), so no executed response is dropped.
 */
final class AsyncAdmission {

    /** Admits every dispatch; {@link #release()} is a no-op. */
    static final AsyncAdmission UNBOUNDED = new AsyncAdmission(null);

    /** {@code null} when unbounded. */
    private final Semaphore permits;

    private AsyncAdmission(Semaphore permits) {
        this.permits = permits;
    }

    /** The admission matching {@code executor}'s capacity. */
    static AsyncAdmission of(Executor executor) {
        if (executor instanceof ThreadPoolExecutor pool
                && pool.getQueue().remainingCapacity() != Integer.MAX_VALUE) {
            long capacity = (long) pool.getMaximumPoolSize()
                    + pool.getQueue().size() + pool.getQueue().remainingCapacity();
            return new AsyncAdmission(new Semaphore((int) Math.min(Integer.MAX_VALUE, capacity)));
        }
        return UNBOUNDED;
    }

    /** Reserves one permit; {@code false} when the executor has no room left. */
    boolean tryAcquire() {
        return permits == null || permits.tryAcquire();
    }

    /** Returns a permit taken by {@link #tryAcquire()}. */
    void release() {
        if (permits != null) {
            permits.release();
        }
    }
}
