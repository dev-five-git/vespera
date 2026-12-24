package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import java.util.Queue;
import java.util.Random;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;

/**
 * {@link VesperaStreamingExecutor} with everything at once: submits, cancels
 * before, while and after a stream runs, threads that cannot start, threads
 * that time out between two streams, and a close.
 */
class VesperaStreamingExecutorStressTest {

    private static final int SUBMITTERS = 4;
    private static final int STREAMS = 250;

    /** One admitted stream and what became of it. */
    private static final class Stream implements Runnable {
        final VesperaStreamingExecutor.Reservation slot;
        final Bounds bounds;
        final AtomicInteger runs = new AtomicInteger();
        final AtomicInteger refusals = new AtomicInteger();
        volatile boolean cancelled;
        volatile boolean closed;

        Stream(VesperaStreamingExecutor.Reservation slot, Bounds bounds) {
            this.slot = slot;
            this.bounds = bounds;
        }

        @Override
        public void run() {
            if (slot.wasRejected()) {
                refusals.incrementAndGet();
                return;
            }
            runs.incrementAndGet();
            bounds.mostRunning.accumulateAndGet(bounds.running.incrementAndGet(), Math::max);
            Thread.onSpinWait();
            bounds.running.decrementAndGet();
        }

        void submit() {
            try {
                slot.execute(this);
            } catch (RejectedExecutionException refused) {
                closed = true;
            }
        }

        void cancel() {
            cancelled = true;
            slot.cancel();
        }
    }

    private static final class Bounds {
        final AtomicInteger running = new AtomicInteger();
        final AtomicInteger mostRunning = new AtomicInteger();
    }

    @Test
    void everyAdmittedStreamEndsOnceAndFreesItsSlot() throws Exception {
        // On a busy machine the time runs out before the rounds do.
        long until = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
        for (int round = 0; round < 12 || round < 60 && System.nanoTime() < until; round++) {
            Random shape = new Random(round);
            int threads = 1 + shape.nextInt(4);
            boolean closes = round % 3 == 0;
            AtomicInteger starts = new AtomicInteger();
            ThreadFactory flaky = task -> {
                if (starts.incrementAndGet() % 5 == 0) {
                    throw new OutOfMemoryError("unable to create native thread");
                }
                return new Thread(task);
            };
            Bounds bounds = new Bounds();
            Queue<Stream> streams = new ConcurrentLinkedQueue<>();
            AtomicReference<Throwable> wrong = new AtomicReference<>();
            try (VesperaStreamingExecutor executor = new VesperaStreamingExecutor(
                    threads, shape.nextInt(9), TimeUnit.MICROSECONDS.toNanos(1 + shape.nextInt(1_000)), flaky)) {
                List<Thread> submitters = java.util.stream.IntStream.range(0, SUBMITTERS).mapToObj(n ->
                        new Thread(() -> {
                            Random random = new Random(n);
                            Stream previous = null;
                            for (int i = 0; i < STREAMS; i++) {
                                VesperaStreamingExecutor.Reservation slot = executor.tryReserve();
                                if (slot == null) {
                                    Thread.yield();
                                    continue;
                                }
                                Stream stream = new Stream(slot, bounds);
                                streams.add(stream);
                                int what = random.nextInt(8);
                                if (what == 0) {
                                    stream.cancel();
                                }
                                stream.submit();
                                if (what == 1) {
                                    stream.cancel();
                                }
                                if (what == 2 && previous != null) {
                                    previous.cancel();
                                }
                                previous = stream;
                            }
                            if (closes && n == 0) {
                                executor.close();
                            }
                        })).toList();
                for (Thread submitter : submitters) {
                    submitter.setUncaughtExceptionHandler((thread, failure) -> wrong.set(failure));
                    submitter.start();
                }
                for (Thread submitter : submitters) {
                    submitter.join();
                }
                assertEquals(null, wrong.get());
                long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20);
                while ((executor.inUse() != 0 || executor.threadCount() != 0) && System.nanoTime() < deadline) {
                    Thread.sleep(1);
                }
                assertEquals(0, executor.inUse(), "round " + round + ": every slot is free");
                assertEquals(0, executor.threadCount(), "round " + round + ": idle threads timed out");
                assertEquals(0, executor.queuedTaskCount());
                assertEquals(0, executor.idleThreadCount());
            }
            assertTrue(bounds.mostRunning.get() <= threads, "round " + round + ": " + bounds.mostRunning);
            for (Stream stream : streams) {
                int ends = stream.runs.get() + stream.refusals.get();
                assertTrue(ends <= 1, "round " + round + ": ran twice");
                if (!stream.cancelled && !stream.closed) {
                    assertEquals(1, ends, "round " + round + ": neither ran nor refused");
                }
                assertTrue(ends == 0 || !stream.closed, "round " + round + ": refused by the close, and yet it ran");
            }
        }
    }
}
