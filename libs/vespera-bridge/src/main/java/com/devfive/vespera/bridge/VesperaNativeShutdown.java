package com.devfive.vespera.bridge;

import java.time.Duration;
import java.util.function.LongPredicate;

/**
 * The native drain behind {@link VesperaBridge#shutdown(Duration)}.
 *
 * <p>It is serialised on its own monitor, never on {@code VesperaBridge.class}:
 * a drain can last up to the timeout (or forever), and init, autoInit and every
 * {@code configure*} take the class monitor. A context starting while the drain
 * runs must not wait for it; it fails fast in
 * {@link VesperaBridgeNativeLifecycle#acquire()} instead.
 */
final class VesperaNativeShutdown {

    private static final Object DRAIN_LOCK = new Object();

    private VesperaNativeShutdown() {
    }

    /**
     * Runs {@code nativeStop} with the timeout in milliseconds, one drain at a
     * time. Returns {@code false} when the native library predates the hook.
     */
    static boolean stop(Duration timeout, LongPredicate nativeStop) {
        synchronized (DRAIN_LOCK) {
            // Visible to VesperaBridgeNativeLifecycle#acquire for the whole drain, so a
            // context starting meanwhile fails fast instead of reporting UP and then 503.
            VesperaBridgeNativeLifecycle.beginDrain();
            try {
                return nativeStop.test(timeoutMillis(timeout));
            } catch (UnsatisfiedLinkError olderNativeLibrary) {
                return false;
            } finally {
                VesperaBridgeNativeLifecycle.endDrain();
            }
        }
    }

    /**
     * {@code timeout} in milliseconds for {@link VesperaBridge#shutdown0}: {@code 0} when
     * negative, {@link Long#MAX_VALUE} when it does not fit a {@code long}
     * ({@code ChronoUnit.FOREVER.getDuration()} — "wait as long as it takes";
     * the native side saturates the deadline).
     */
    static long timeoutMillis(Duration timeout) {
        if (timeout.isNegative()) {
            return 0;
        }
        try {
            return timeout.toMillis();
        } catch (ArithmeticException tooLong) {
            return Long.MAX_VALUE;
        }
    }
}
