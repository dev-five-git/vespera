package com.devfive.vespera.bridge;

import static org.assertj.core.api.Assertions.assertThat;
import static org.junit.jupiter.api.Assertions.assertEquals;

import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.ApplicationContextRunner;

/**
 * {@link VesperaBridgeNativeLifecycle}: the runtime is shared by every context
 * of the JVM, so an auto-initialising context that closes with
 * {@code shutdown-on-close} stops it only when no other live context remains.
 */
@ExtendWith(NativeConfigReset.class)
class VesperaBridgeNativeLifecycleTest {

    private static final Duration TIMEOUT = Duration.ofSeconds(3);

    /**
     * The stop fires only when no lease is live at all ({@code liveLeases == 0}),
     * so a test that expects it must start from zero: a lease another test in
     * this JVM leaked would otherwise hide the stop (or consume a pending one).
     */
    private static void requireNoLeakedLeases() {
        // An assertion, not an assumption: a leaked lease must FAIL these tests,
        // never skip them (a skipped lifecycle test proves nothing).
        assertEquals(0, VesperaBridgeNativeLifecycle.liveLeases(),
                "another test left a live lease on the shared lifecycle");
    }

    @Test
    void ownerClosingWhileAnotherContextIsLiveDoesNotStopTheRuntime() {
        requireNoLeakedLeases();
        int base = VesperaBridgeNativeLifecycle.liveLeases();
        List<Duration> stops = new ArrayList<>();
        VesperaBridgeNativeLifecycle.Lease owner = VesperaBridgeNativeLifecycle.acquire();
        VesperaBridgeNativeLifecycle.Lease other = VesperaBridgeNativeLifecycle.acquire();
        assertEquals(base + 2, VesperaBridgeNativeLifecycle.liveLeases());

        // The owner (auto-initialised, shutdown-on-close=true) closes first:
        // the other context still dispatches through the shared runtime.
        VesperaBridgeNativeLifecycle.release(owner, true, TIMEOUT, stops::add);
        assertEquals(List.of(), stops, "a live context still needs the runtime");
        assertEquals(base + 1, VesperaBridgeNativeLifecycle.liveLeases());

        // The last context closes without owning the library: the deferred
        // stop the owner asked for runs now, once, with the owner's timeout.
        VesperaBridgeNativeLifecycle.release(other, false, Duration.ZERO, stops::add);
        assertEquals(List.of(TIMEOUT), stops);
        assertEquals(base, VesperaBridgeNativeLifecycle.liveLeases());
    }

    @Test
    void lastCloseOfTheOwnerStopsWithItsTimeout() {
        requireNoLeakedLeases();
        List<Duration> stops = new ArrayList<>();
        VesperaBridgeNativeLifecycle.Lease owner = VesperaBridgeNativeLifecycle.acquire();
        VesperaBridgeNativeLifecycle.release(owner, true, TIMEOUT, stops::add);
        assertEquals(List.of(TIMEOUT), stops);
    }

    @Test
    void contextThatDoesNotOwnTheLibraryNeverStopsIt() {
        List<Duration> stops = new ArrayList<>();
        VesperaBridgeNativeLifecycle.Lease lease = VesperaBridgeNativeLifecycle.acquire();
        VesperaBridgeNativeLifecycle.release(lease, false, TIMEOUT, stops::add);
        assertEquals(List.of(), stops);
    }

    @Test
    void releaseIsIdempotentAndIgnoresMissingLeases() {
        requireNoLeakedLeases();
        int base = VesperaBridgeNativeLifecycle.liveLeases();
        List<Duration> stops = new ArrayList<>();
        VesperaBridgeNativeLifecycle.Lease lease = VesperaBridgeNativeLifecycle.acquire();
        VesperaBridgeNativeLifecycle.release(null, true, TIMEOUT, stops::add);
        VesperaBridgeNativeLifecycle.release(lease, true, TIMEOUT, stops::add);
        VesperaBridgeNativeLifecycle.release(lease, true, TIMEOUT, stops::add);
        assertEquals(List.of(TIMEOUT), stops, "a second release must not stop again");
        assertEquals(base, VesperaBridgeNativeLifecycle.liveLeases());
    }

    @Test
    void closingAnOwnerThatHasNoLeaseDoesNothing() {
        List<Duration> stops = new ArrayList<>();
        new VesperaBridgeNativeSettings(true, null, true, TIMEOUT).close(stops::add);
        assertEquals(List.of(), stops);
    }

    @Test
    void applicationContextHoldsALeaseUntilItCloses() {
        int base = VesperaBridgeNativeLifecycle.liveLeases();
        new ApplicationContextRunner()
                .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class))
                .run(ctx -> {
                    assertThat(ctx).hasNotFailed();
                    assertEquals(base + 1, VesperaBridgeNativeLifecycle.liveLeases());
                });
        assertEquals(base, VesperaBridgeNativeLifecycle.liveLeases(),
                "closing the context releases its lease exactly once");
    }
}
