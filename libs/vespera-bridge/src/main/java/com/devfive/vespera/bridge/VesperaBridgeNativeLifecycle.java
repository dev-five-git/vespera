package com.devfive.vespera.bridge;

import java.time.Duration;
import java.util.function.Consumer;

/**
 * Per-JVM reference count of the Spring contexts that use the native runtime.
 *
 * <p>The native library is initialised once per JVM and
 * {@link VesperaBridge#shutdown(Duration)} stops the one shared runtime for
 * every context in it, while {@code shutdown-on-close} is decided per context.
 * A context that auto-initialised the library and asked for the shutdown must
 * therefore not stop a runtime another live context still dispatches through:
 * the stop is deferred until the last live context releases its lease, and
 * then runs once.
 *
 * <p>The stop itself (which may drain in-flight dispatches for a long time) runs
 * outside {@link #LOCK}, so a context starting in the meantime never waits for
 * the drain; it fails fast in {@link #acquire()} instead, because a runtime that
 * is stopping or stopped cannot serve it.
 */
final class VesperaBridgeNativeLifecycle {

    private static final Object LOCK = new Object();
    /** Leases acquired and not yet released. Guarded by {@link #LOCK}. */
    private static int liveLeases;
    /**
     * Timeout of the stop an auto-initialising owner requested with
     * {@code shutdown-on-close=true}, or null when none is pending. Guarded by
     * {@link #LOCK}.
     */
    private static Duration pendingStopTimeout;
    /** True while a decided stop runs outside {@link #LOCK}. Guarded by {@link #LOCK}. */
    private static boolean stopping;
    /**
     * Native drains running now, whether decided by the last live context or
     * requested by the application through {@link VesperaBridge#shutdown}.
     * Guarded by {@link #LOCK}.
     */
    private static int drains;

    private VesperaBridgeNativeLifecycle() {
    }

    /** A drain starts; {@link #acquire()} refuses until the matching {@link #endDrain()}. */
    static void beginDrain() {
        synchronized (LOCK) {
            drains++;
        }
        // The runtime is going away: nothing will dispatch through the pooled
        // direct buffers again, so the idle grown ones are released now.
        DirectIdleSweep.drain();
    }

    /** The drain started by {@link #beginDrain()} returned or threw. */
    static void endDrain() {
        synchronized (LOCK) {
            drains--;
        }
    }

    /** One context's hold on the runtime; {@link #release} is idempotent per lease. */
    static final class Lease {
        private boolean held = true;
    }

    /**
     * Takes a lease for a context that applied the native settings.
     *
     * @throws IllegalStateException when the shared runtime is stopping or was
     *     stopped: such a context would answer {@code 503} to every request
     */
    static Lease acquire() {
        synchronized (LOCK) {
            if (stopping || drains > 0 || VesperaBridge.isShutdown()) {
                throw new IllegalStateException("the native runtime of this JVM is shut down"
                        + " or shutting down; a Spring context started now cannot dispatch");
            }
            liveLeases++;
            return new Lease();
        }
    }

    /**
     * A context closed. {@code requestStop} is true when this context owns the
     * library and has {@code shutdown-on-close=true}; its {@code timeout} is
     * then the one the stop uses. The runtime is stopped once no lease is live
     * and a stop was requested by any context; a null or already released
     * lease is ignored.
     */
    static void release(Lease lease, boolean requestStop, Duration timeout,
            Consumer<Duration> shutdown) {
        Duration stopTimeout = null;
        boolean last;
        synchronized (LOCK) {
            if (lease == null || !lease.held) {
                return;
            }
            lease.held = false;
            liveLeases--;
            last = liveLeases == 0;
            if (requestStop) {
                pendingStopTimeout = timeout;
            }
            if (liveLeases == 0 && pendingStopTimeout != null) {
                stopTimeout = pendingStopTimeout;
                pendingStopTimeout = null;
                stopping = true;
            }
        }
        if (last) {
            // No context is left to dispatch: the idle grown direct buffers go
            // now, and the sweeper thread with them (it would otherwise linger
            // for up to its backed-off idle period, holding the class loader
            // of a stopped web application).
            DirectIdleSweep.drain();
        }
        if (stopTimeout != null) {
            try {
                shutdown.accept(stopTimeout);
            } finally {
                synchronized (LOCK) {
                    stopping = false;
                }
            }
        }
    }

    /** Leases currently held by live contexts (tests and diagnostics). */
    static int liveLeases() {
        synchronized (LOCK) {
            return liveLeases;
        }
    }
}
