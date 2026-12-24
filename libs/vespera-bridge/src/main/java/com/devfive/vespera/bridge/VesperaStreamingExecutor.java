package com.devfive.vespera.bridge;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.Semaphore;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicIntegerFieldUpdater;
import java.util.concurrent.locks.Condition;
import java.util.concurrent.locks.ReentrantLock;

/**
 * Dedicated, bounded thread pool for the WebFlux proxy's blocking
 * response-streaming dispatches ({@code text/event-stream} / NDJSON).
 *
 * <p>Each streamed response holds one thread for its whole lifetime (the
 * native streaming symbol blocks until the Rust body ends), so running them on
 * Reactor's shared {@code boundedElastic} scheduler let many SSE clients starve
 * every other blocking task of the application. This pool is private to
 * vespera and capped twice:
 *
 * <ul>
 *   <li>{@code maxThreads} streams run concurrently;</li>
 *   <li>{@code maxQueued} more wait (FIFO) for a free thread;</li>
 *   <li>beyond that {@link VesperaReactiveProxyHandler} answers {@code 503}
 *       ({@link ProxyErrors#STREAMING_SATURATED}) before anything is
 *       committed.</li>
 * </ul>
 *
 * <p>A stream is handed to an idle thread whenever one is waiting, the one
 * that went idle last; a new thread starts only when none is (up to
 * {@code maxThreads}). Idle threads time out after
 * {@value #KEEP_ALIVE_SECONDS} s, also while a few streams keep coming: those
 * stay on the same few threads instead of taking turns on every thread the
 * last burst started. All are
 * daemon threads named {@code vespera-streaming-N}. {@link #close()} (called
 * by Spring when the context closes) stops accepting streams and lets the
 * running and queued ones finish.
 */
public final class VesperaStreamingExecutor implements AutoCloseable {

    /** Default queue cap ({@code vespera.bridge.reactive-streaming.max-queued}). */
    public static final int DEFAULT_MAX_QUEUED = 100;

    static final long KEEP_ALIVE_SECONDS = 60;

    private final int maxThreads;
    private final int maxQueued;
    private final Workers pool;
    /** One permit per admitted stream (running or queued). */
    private final Semaphore permits;

    /**
     * @param maxThreads concurrent streams; {@code <= 0} = {@link #defaultMaxThreads()}
     * @param maxQueued  streams waiting for a thread; negative = {@code 0}
     */
    public VesperaStreamingExecutor(int maxThreads, int maxQueued) {
        this(maxThreads, maxQueued, TimeUnit.SECONDS.toNanos(KEEP_ALIVE_SECONDS));
    }

    /** As {@link #VesperaStreamingExecutor(int, int)} with an explicit idle-thread keep-alive (tests). */
    VesperaStreamingExecutor(int maxThreads, int maxQueued, long keepAliveNanos) {
        this(maxThreads, maxQueued, keepAliveNanos, Thread::new);
    }

    /** As above, with the factory creating the pool threads (tests inject start failures). */
    VesperaStreamingExecutor(int maxThreads, int maxQueued, long keepAliveNanos, ThreadFactory threadFactory) {
        this.maxThreads = maxThreads > 0 ? maxThreads : defaultMaxThreads();
        this.maxQueued = Math.max(0, maxQueued);
        // Unbounded queue: admission is enforced by the permits, so a thread
        // still finishing a task can never make execute() reject a stream
        // that was already admitted.
        this.pool = new Workers(this.maxThreads, keepAliveNanos, threadFactory);
        // long math: maxThreads + maxQueued may exceed Integer.MAX_VALUE (saturate).
        this.permits = new Semaphore(capacity(this.maxThreads, this.maxQueued));
    }

    /** {@code maxThreads + maxQueued}, saturated at {@link Integer#MAX_VALUE} instead of overflowing. */
    static int capacity(int maxThreads, int maxQueued) {
        return (int) Math.min(Integer.MAX_VALUE, (long) maxThreads + (long) maxQueued);
    }

    /** {@code 10 × availableProcessors()} — the cap of Reactor's {@code boundedElastic}. */
    public static int defaultMaxThreads() {
        return 10 * Runtime.getRuntime().availableProcessors();
    }

    public int maxThreads() {
        return maxThreads;
    }

    public int maxQueued() {
        return maxQueued;
    }

    /** Streams currently admitted (running or queued). */
    public int inUse() {
        return capacity(maxThreads, maxQueued) - permits.availablePermits();
    }

    /** Live pool threads (test probe). */
    int threadCount() {
        return pool.threadCount();
    }

    /** Pool threads waiting for a task (test probe). */
    int idleThreadCount() {
        return pool.idleCount();
    }

    /** Tasks waiting in the pool queue (test probe). */
    int queuedTaskCount() {
        return pool.queuedCount();
    }

    /** Whether {@link #close()} was called. */
    public boolean isClosed() {
        return pool.isShutdown();
    }

    /**
     * Admit one stream, or {@code null} when {@code maxThreads + maxQueued}
     * streams are already admitted (or the pool is closed). Lock-free: one
     * volatile read and one semaphore CAS (every implicitly streamed GET of
     * the WebFlux proxy passes here).
     */
    Reservation tryReserve() {
        if (pool.isShutdown() || !permits.tryAcquire()) {
            return null;
        }
        return new Reservation();
    }

    /** Stops accepting streams; running and queued ones finish (threads are daemons). */
    @Override
    public void close() {
        pool.shutdown();
    }

    /**
     * One admitted stream, which is also the {@link Executor} of its single
     * task and that task's pooled form (one object per stream): the task runs
     * on the pool and frees the slot when it ends; {@link #cancel()} frees a
     * slot whose task has not started running yet: never submitted, or
     * submitted but still waiting in the pool queue (the client went away
     * while queued). A cancelled queued task is removed from the queue and,
     * should a worker already have taken it, skipped: the native dispatch
     * never runs for a disconnected client.
     *
     * <p>A queued task can also be dropped by the pool: when a thread start
     * fails (thread exhaustion) and no pool thread is left at all (busy ones
     * still take the queue when their streams end). Its slot is then freed,
     * {@link #wasRejected()} turns {@code true}, and the task is run once on
     * the rejecting thread so its owner can fail at once (the first thing the
     * proxy's stream asks; {@link #rejection()} is the reason), which the
     * proxy answers like a saturated pool instead of waiting for a thread that
     * may never start.
     */
    final class Reservation implements Executor, Workers.Task {
        private static final int RESERVED = 0;
        private static final int QUEUED = 1;
        private static final int RUNNING = 2;
        /** Terminal: the task never ran (cancelled or rejected) and its permit was released. */
        private static final int RELEASED = 3;
        /** Terminal: the task ended (or the closed pool refused it) and its permit was released. */
        private static final int DONE = 4;

        private static final AtomicIntegerFieldUpdater<Reservation> STATE =
                AtomicIntegerFieldUpdater.newUpdater(Reservation.class, "state");

        private volatile int state = RESERVED;
        /** The submitted task (set before it is published to the pool). */
        private volatile Runnable task;
        private volatile RejectedExecutionException rejection;
        /** An {@link Error} the running task caught to end its stream; rethrown when it returns (pool thread only). */
        private Error fatal;

        /** Whether the pool refused the task (closed, or dropped it unrun): its slot is already free. */
        boolean wasRejected() {
            return rejection != null;
        }

        /** Why the pool refused the task, or {@code null}: {@link #wasRejected()}. */
        RejectedExecutionException rejection() {
            return rejection;
        }

        /** Throws {@link #rejection()}, if there is one. */
        void throwIfRejected() {
            if (rejection != null) {
                throw rejection;
            }
        }

        /**
         * Called by the running task (on its pool thread) for an {@link Error}
         * it had to catch so its stream could be terminated: the pool rethrows
         * it as soon as the task returns, so the thread sees the Error exactly
         * as if the task had let it through (reported to the thread's uncaught
         * exception handler; the slot is freed first).
         */
        void rethrowAfterRun(Error error) {
            fatal = error;
        }

        /** This stream's executor (itself): runs the (single) task on the pool; later tasks are ignored. */
        Executor executor() {
            return this;
        }

        @Override
        public void execute(Runnable submitted) {
            // Claim the reservation BEFORE publishing the task: an ignored later
            // task of the same reservation must not overwrite `task`, or the
            // pool would run the wrong one.
            if (!STATE.compareAndSet(this, RESERVED, QUEUED)) {
                return;
            }
            task = submitted;
            try {
                pool.execute(this);
            } catch (RejectedExecutionException closed) {
                rejection = closed;
                release();
                throw closed;
            }
            // cancel() may have run between the claim and the submit (it
            // found nothing to remove yet): drop the queued task now. A
            // worker that already took it skips it (QUEUED -> RUNNING
            // fails), so the native dispatch still never runs. A task that
            // already ran to its end (DONE) is not in the queue: no lock.
            if (state == RELEASED) {
                pool.remove(this);
            }
        }

        /**
         * Free the slot when the task has not started running (the stream was
         * cancelled first, possibly while queued); a no-op once it runs or ended.
         */
        void cancel() {
            while (true) {
                int current = state;
                if (current != RESERVED && current != QUEUED) {
                    return;
                }
                if (STATE.compareAndSet(this, current, RELEASED)) {
                    permits.release();
                    if (current == QUEUED) {
                        pool.remove(this);
                    }
                    return;
                }
            }
        }

        private void release() {
            if (STATE.getAndSet(this, DONE) < RELEASED) {
                permits.release();
            }
        }

        /** Pool side: run the task unless it was cancelled (or rejected) while it waited in the queue. */
        @Override
        public void run() {
            if (!STATE.compareAndSet(this, QUEUED, RUNNING)) {
                return;
            }
            try {
                task.run();
            } finally {
                release();
            }
            Error rethrown = fatal;
            if (rethrown != null) {
                fatal = null;
                throw rethrown;
            }
        }

        /** Pool side: the queued task was dropped unrun — free the slot, then let the task fail its owner. */
        @Override
        public void reject(RejectedExecutionException failure) {
            if (STATE.compareAndSet(this, QUEUED, RELEASED)) {
                rejection = failure;
                permits.release();
                try {
                    task.run();
                } catch (RuntimeException | Error failed) {
                    Workers.report(failed);
                }
            }
        }
    }

    /**
     * Minimal thread pool capped at {@code maxThreads}. A
     * {@code ThreadPoolExecutor} with {@code core == max} starts a new thread
     * for every task while below the core size, even when idle threads
     * wait, so work rotates through all of them and each one keeps timing
     * out and being recreated. Here a task goes to the thread that went idle
     * last (each waits on its own condition; one shared condition wakes the
     * longest waiting thread, so any trickle of tasks would keep every thread
     * of a past burst alive), and a thread starts only when no idle one can
     * take it. All
     * bookkeeping runs under one lock, so a thread timing out can never
     * strand a queued task. When a thread fails to start and no pool thread
     * is left, the queued tasks are rejected ({@link Task#reject}) instead of
     * waiting for a thread that may never start.
     */
    static final class Workers {
        /** A pool task that can be dropped unrun. */
        interface Task extends Runnable {
            /** The pool dropped this queued task without running it. */
            void reject(RejectedExecutionException failure);
        }

        private final int maxThreads;
        private final long keepAliveNanos;
        private final ThreadFactory threadFactory;
        private final AtomicInteger seq = new AtomicInteger(1);
        private final ReentrantLock lock = new ReentrantLock();
        private final ArrayDeque<Task> queue = new ArrayDeque<>();
        /** Waiting threads no task woke yet, the one that went idle last at the end. */
        private final ArrayDeque<Worker> waiting = new ArrayDeque<>();
        /** Live threads, including the ones still {@link #starting}. */
        private int threads;
        /** Threads counted in {@link #threads} that have not entered {@link #work} yet. */
        private int starting;
        /** Threads inside their wait, woken ones that have not run yet included. */
        private int idle;
        /** Written under the lock; volatile so {@link #isShutdown()} reads it without the lock. */
        private volatile boolean shutdown;

        Workers(int maxThreads, long keepAliveNanos, ThreadFactory threadFactory) {
            this.maxThreads = maxThreads;
            this.keepAliveNanos = keepAliveNanos;
            this.threadFactory = threadFactory;
        }

        void execute(Task task) {
            int spawn;
            lock.lock();
            try {
                if (shutdown) {
                    throw new RejectedExecutionException("vespera streaming executor is closed");
                }
                queue.addLast(task);
                // An idle thread not yet claimed by an earlier queued task takes
                // it. Otherwise start a thread for it, and one more when an
                // earlier task is still waiting for a thread that failed to
                // start (its own start was the only one ever tried for it):
                // without the second one the pool would stay one task behind,
                // each new stream starting the thread that serves the previous
                // one, although it is below maxThreads.
                spawn = Math.max(0, Math.min(Math.min(queue.size() - idle - starting, maxThreads - threads), 2));
                if (spawn > 0) {
                    threads += spawn;
                    starting += spawn;
                } else {
                    Worker last = waiting.pollLast();
                    if (last != null) {
                        last.listed = false;
                        last.woken.signal();
                    }
                }
            } finally {
                lock.unlock();
            }
            for (int i = 0; i < spawn; i++) {
                startThread();
            }
        }

        /**
         * Start one pool thread counted (by the caller, under the lock) in
         * {@link #threads} and {@link #starting}. On failure the count is
         * undone. When no pool thread is left at all, every queued task is
         * rejected, newest first (a task a running worker already took is not
         * in the queue, so it keeps its slot). While other threads live, the
         * queue stays: they take those tasks once their streams end.
         */
        private void startThread() {
            Throwable failed;
            try {
                Thread thread = threadFactory.newThread(new Worker());
                thread.setName("vespera-streaming-" + seq.getAndIncrement());
                thread.setDaemon(true);
                thread.start();
                return;
            } catch (OutOfMemoryError | RuntimeException startFailure) {
                failed = startFailure;
            }
            List<Task> stranded = new ArrayList<>();
            lock.lock();
            try {
                threads--;
                starting--;
                // Only a pool with no live worker left can never run the queue:
                // busy workers take queued tasks when their streams end, so
                // those tasks keep waiting (and their slots) instead of a 503.
                if (threads == 0) {
                    while (!queue.isEmpty()) {
                        stranded.add(queue.pollLast());
                    }
                }
            } finally {
                lock.unlock();
            }
            for (Task task : stranded) {
                task.reject(new RejectedExecutionException("cannot start a streaming thread", failed));
            }
        }

        void remove(Runnable task) {
            lock.lock();
            try {
                queue.remove(task);
            } finally {
                lock.unlock();
            }
        }

        /** Stop accepting tasks; queued ones still run, then the threads exit. */
        void shutdown() {
            lock.lock();
            try {
                shutdown = true;
                // They unlist themselves once they run.
                for (Worker worker : waiting) {
                    worker.woken.signal();
                }
            } finally {
                lock.unlock();
            }
        }

        boolean isShutdown() {
            return shutdown;
        }

        int threadCount() {
            lock.lock();
            try {
                return threads;
            } finally {
                lock.unlock();
            }
        }

        int idleCount() {
            lock.lock();
            try {
                return idle;
            } finally {
                lock.unlock();
            }
        }

        int queuedCount() {
            lock.lock();
            try {
                return queue.size();
            } finally {
                lock.unlock();
            }
        }

        /** One pool thread. */
        private final class Worker implements Runnable {
            final Condition woken = lock.newCondition();
            /** Whether it is in {@link #waiting}. */
            boolean listed;

            @Override
            public void run() {
                work(this);
            }
        }

        private void work(Worker worker) {
            lock.lock();
            try {
                starting--;
            } finally {
                lock.unlock();
            }
            boolean exitedNormally = false;
            try {
                Runnable task;
                while ((task = next(worker)) != null) {
                    try {
                        task.run();
                    } catch (RuntimeException | Error failed) {
                        report(failed);
                    }
                }
                exitedNormally = true;
            } finally {
                if (!exitedNormally) {
                    workerDied();
                }
            }
        }

        /**
         * Same as a ThreadPoolExecutor worker, but the thread survives: report
         * the failure and take the next task. A throwing handler (an
         * application default handler that rethrows, or one failing under
         * OOM) must not end the thread either: it would stay counted in
         * {@code threads}, and after {@code maxThreads} such deaths no thread
         * would ever start again to drain the queue.
         */
        static void report(Throwable failed) {
            Thread current = Thread.currentThread();
            try {
                current.getUncaughtExceptionHandler().uncaughtException(current, failed);
            } catch (RuntimeException | Error ignored) {
                // Nowhere left to report it.
            }
        }

        /**
         * A worker left its loop abnormally ({@link #next} threw): uncount
         * it and, when queued tasks have no idle thread to take them, start a
         * replacement so they are not stranded (a replacement that fails to
         * start rejects them, see {@link #startThread()}).
         */
        private void workerDied() {
            boolean spawn;
            lock.lock();
            try {
                threads--;
                spawn = queue.size() > idle + starting && threads < maxThreads;
                if (spawn) {
                    threads++;
                    starting++;
                }
            } finally {
                lock.unlock();
            }
            if (spawn) {
                startThread();
            }
        }

        /** The next queued task, or {@code null} when {@code worker}'s thread should exit. */
        private Runnable next(Worker worker) {
            lock.lock();
            try {
                long remaining = keepAliveNanos;
                while (true) {
                    Task task = queue.pollFirst();
                    if (task != null) {
                        return task;
                    }
                    if (shutdown || remaining <= 0) {
                        threads--;
                        return null;
                    }
                    waiting.addLast(worker);
                    worker.listed = true;
                    idle++;
                    try {
                        remaining = worker.woken.awaitNanos(remaining);
                    } catch (InterruptedException interrupted) {
                        // vespera never interrupts its pool threads: treat
                        // it as the keep-alive expiring.
                        remaining = 0;
                    } finally {
                        idle--;
                        if (worker.listed) {
                            // Not woken for a task: the keep-alive, a shutdown.
                            worker.listed = false;
                            waiting.remove(worker);
                        }
                    }
                }
            } finally {
                lock.unlock();
            }
        }
    }
}
