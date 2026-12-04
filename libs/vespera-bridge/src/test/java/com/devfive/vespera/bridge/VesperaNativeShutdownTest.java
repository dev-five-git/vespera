package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.time.Duration;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;

/**
 * A native drain must not hold the {@code VesperaBridge.class} monitor: a context
 * starting while another context's shutdown-on-close stop runs has to fail fast,
 * not wait for the whole drain.
 */
class VesperaNativeShutdownTest {

    private static final Duration TIMEOUT = Duration.ofSeconds(30);
    private static final long BOUNDED_WAIT_SECONDS = 10;

    @Test
    void timeoutMillisClampsNegativeAndSaturatesHugeDurations() {
        assertEquals(0, VesperaNativeShutdown.timeoutMillis(Duration.ofSeconds(-1)));
        assertEquals(1500, VesperaNativeShutdown.timeoutMillis(Duration.ofMillis(1500)));
        assertEquals(Long.MAX_VALUE, VesperaNativeShutdown.timeoutMillis(Duration.ofSeconds(Long.MAX_VALUE)));
    }

    @Test
    void anOlderNativeLibraryWithoutTheHookReportsNotStopped() {
        assertFalse(VesperaNativeShutdown.stop(TIMEOUT, millis -> {
            throw new UnsatisfiedLinkError("shutdown0");
        }));
        assertTrue(VesperaNativeShutdown.stop(TIMEOUT, millis -> millis == 30_000));
    }

    @Test
    void anApplicationDrainRefusesNewLeasesWhileItRunsAndAllowsThemAfterwards() throws Exception {
        // Not the lifecycle's release-driven stop: VesperaBridge.shutdown drains directly,
        // so only the drain itself marks the runtime as stopping.
        CountDownLatch draining = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        Thread drainer = new Thread(() -> VesperaNativeShutdown.stop(TIMEOUT, millis -> {
            draining.countDown();
            try {
                release.await(BOUNDED_WAIT_SECONDS, TimeUnit.SECONDS);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
            return true;
        }), "application-drain");
        drainer.start();
        try {
            assertTrue(draining.await(BOUNDED_WAIT_SECONDS, TimeUnit.SECONDS), "the drain never started");
            assertThrows(IllegalStateException.class, VesperaBridgeNativeLifecycle::acquire);
        } finally {
            release.countDown();
            drainer.join(TimeUnit.SECONDS.toMillis(BOUNDED_WAIT_SECONDS));
        }
        // The drain returned and the runtime was not shut down through VesperaBridge.shutdown.
        VesperaBridgeNativeLifecycle.Lease lease = VesperaBridgeNativeLifecycle.acquire();
        VesperaBridgeNativeLifecycle.release(lease, false, TIMEOUT, ignored -> { });
    }

    @Test
    void aContextStartingDuringTheDrainIsNotBlockedByTheClassMonitorAndFailsFast() throws Exception {
        Field nativeField = VesperaBridge.class.getDeclaredField("nativeLoaded");
        Field loadedField = VesperaBridge.class.getDeclaredField("loaded");
        Field nameField = VesperaBridge.class.getDeclaredField("loadedLibraryName");
        nativeField.setAccessible(true);
        loadedField.setAccessible(true);
        nameField.setAccessible(true);
        boolean prevNative = nativeField.getBoolean(null);
        boolean prevLoaded = loadedField.getBoolean(null);
        Object prevName = nameField.get(null);

        CountDownLatch draining = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        // The stop the last owner requested: its drain blocks until the test releases it.
        Thread closer = new Thread(() -> {
            VesperaBridgeNativeLifecycle.Lease owner = VesperaBridgeNativeLifecycle.acquire();
            VesperaBridgeNativeLifecycle.release(owner, true, TIMEOUT, timeout ->
                    VesperaNativeShutdown.stop(timeout, millis -> {
                        draining.countDown();
                        try {
                            release.await(BOUNDED_WAIT_SECONDS, TimeUnit.SECONDS);
                        } catch (InterruptedException interrupted) {
                            Thread.currentThread().interrupt();
                        }
                        return true;
                    }));
        }, "drain-owner");
        try {
            nativeField.setBoolean(null, true);
            loadedField.setBoolean(null, true);
            nameField.set(null, "libA");
            closer.start();
            assertTrue(draining.await(BOUNDED_WAIT_SECONDS, TimeUnit.SECONDS), "the drain never started");

            // A second context auto-initialising the same library while the drain runs.
            // It must complete promptly (the drain holds only its own monitor) ...
            CompletableFuture<Boolean> starting = CompletableFuture.supplyAsync(
                    () -> VesperaBridgeNativeSettings.autoInit("libA"));
            assertFalse(starting.get(BOUNDED_WAIT_SECONDS, TimeUnit.SECONDS));
            // ... and fail fast in the lifecycle instead of waiting for the drain.
            assertThrows(IllegalStateException.class, VesperaBridgeNativeLifecycle::acquire);
        } finally {
            release.countDown();
            closer.join(TimeUnit.SECONDS.toMillis(BOUNDED_WAIT_SECONDS));
            nativeField.setBoolean(null, prevNative);
            loadedField.setBoolean(null, prevLoaded);
            nameField.set(null, prevName);
        }
    }
}
