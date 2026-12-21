package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.management.ThreadMXBean;
import java.lang.management.ManagementFactory;
import org.junit.jupiter.api.Assumptions;

/**
 * Allocation budgets for the proxy / client request paths: bytes allocated per
 * request on the calling thread ({@code ThreadMXBean.getThreadAllocatedBytes}),
 * which — unlike a timing — does not depend on the machine or its load (runs
 * differ by a few percent at most: the JIT removes an allocation or not), so
 * it can gate in the ordinary {@code ./gradlew test}.
 *
 * <p>How a budget is measured: {@link #WARMUP} untimed requests (class loading,
 * lazily created per-thread buffers), then {@link #ROUNDS} rounds of
 * {@link #OPS} requests; the <em>smallest</em> round counts (a round can only
 * be inflated — by a TLAB refill that is accounted in one step on some JVMs, by
 * a class initialised late — never deflated). The JIT may remove allocations
 * (escape analysis) but never adds any, so a measured value is at most the
 * budget on every tier.
 *
 * <p>A budget is an upper bound with {@link #SLACK_PERCENT} of headroom over
 * the value measured when it was written (the largest of several runs on
 * both Spring lines; JDK lines differ slightly too). Going over it means a request now allocates more:
 * either remove the allocation or, when it is intended, raise the budget in
 * the same commit and say why. {@code -Dvespera.allocBudget.print=true} prints
 * every measured value ({@code VESPERA_BUDGET name bytes/op}).
 */
final class AllocationBudget {
    private AllocationBudget() {}

    static final int WARMUP = 6_000;
    static final int ROUNDS = 5;
    static final int OPS = 500;
    static final int SLACK_PERCENT = 12;

    @FunctionalInterface
    interface Op {
        void run() throws Exception;
    }

    private static ThreadMXBean threadMx() {
        java.lang.management.ThreadMXBean base = ManagementFactory.getThreadMXBean();
        Assumptions.assumeTrue(base instanceof ThreadMXBean, "no com.sun.management.ThreadMXBean");
        ThreadMXBean tmx = (ThreadMXBean) base;
        Assumptions.assumeTrue(tmx.isThreadAllocatedMemorySupported(), "thread allocation not supported");
        if (!tmx.isThreadAllocatedMemoryEnabled()) {
            tmx.setThreadAllocatedMemoryEnabled(true);
        }
        return tmx;
    }

    /** Bytes allocated per {@code op} on this thread (see the class comment). */
    static long bytesPerOp(Op op) throws Exception {
        ThreadMXBean tmx = threadMx();
        long thread = Thread.currentThread().getId();
        for (int i = 0; i < WARMUP; i++) {
            op.run();
        }
        long best = Long.MAX_VALUE;
        for (int round = 0; round < ROUNDS; round++) {
            long before = tmx.getThreadAllocatedBytes(thread);
            for (int i = 0; i < OPS; i++) {
                op.run();
            }
            long after = tmx.getThreadAllocatedBytes(thread);
            best = Math.min(best, (after - before) / OPS);
        }
        return best;
    }

    /**
     * Measure {@code op} and require at most {@code measuredWhenWritten} bytes
     * per request plus the slack. Returns the measured value.
     */
    static long assertWithin(String name, long measuredWhenWritten, Op op) throws Exception {
        return assertWithin(name, measuredWhenWritten, bytesPerOp(op));
    }

    /** {@link #assertWithin(String, long, Op)} for a value already measured (a difference of two). */
    static long assertWithin(String name, long measuredWhenWritten, long bytes) {
        if (Boolean.getBoolean("vespera.allocBudget.print")) {
            System.out.println("VESPERA_BUDGET " + name + " " + bytes);
        }
        long budget = measuredWhenWritten + measuredWhenWritten * SLACK_PERCENT / 100;
        assertTrue(bytes <= budget, name + " allocates " + bytes + " bytes per request, budget "
                + budget + " (" + measuredWhenWritten + " when written + " + SLACK_PERCENT
                + "%): remove the new allocation, or raise the budget in the same change and say why");
        return bytes;
    }
}
