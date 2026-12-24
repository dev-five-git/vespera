package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;

/** Runtime start hook + upload-producer knob of {@link VesperaNativeConfig}. */
@ExtendWith(NativeConfigReset.class)
class NativeConfigLifecycleTest {

    @Test
    void startRuntimeToleratesAnOlderNativeLibrary() {
        // No native library in unit tests: the symbol is missing, as in an older one.
        assertFalse(VesperaNativeConfig.startRuntimeIfNeeded());
    }

    @Test
    void everyKnobIsHandedToItsOwnNativeHook() {
        Map<String, String> hooks = new TreeMap<>();
        for (VesperaNativeConfig.Knob knob : NativeConfigReset.knobs()) {
            assertEquals("vespera." + knob.label, knob.property);
            // The link error of a missing symbol names the method that was called.
            String missing = assertThrows(UnsatisfiedLinkError.class,
                    () -> VesperaNativeConfig.handOver(knob.label, 1)).getMessage();
            hooks.put(knob.label, missing.replaceAll(".*[.](\\w+[.]\\w+[(]\\w+[)]).*", "$1"));
        }
        assertEquals(new TreeMap<>(Map.ofEntries(
                Map.entry("runtime.workerThreads", "VesperaBridge.configureRuntime0(int)"),
                Map.entry("runtime.maxBlockingThreads", "VesperaBridge.configureMaxBlockingThreads0(int)"),
                Map.entry("limits.maxRequestBytes", "VesperaBridge.configureMaxRequestBytes0(long)"),
                Map.entry("limits.maxStreamingRequestBytes",
                        "VesperaBridge.configureMaxStreamingRequestBytes0(long)"),
                Map.entry("limits.maxBufferedResponseBytes",
                        "VesperaBridge.configureMaxBufferedResponseBytes0(long)"),
                Map.entry("dispatch.timeoutMillis", "VesperaBridge.configureDispatchTimeout0(long)"),
                Map.entry("async.maxInFlight", "VesperaBridge.configureAsyncMaxInFlight0(int)"),
                Map.entry("streaming.maxRequestProducers", "VesperaNativeConfig.configureMaxRequestProducers0(long)"),
                Map.entry("streaming.inlinePulls", "VesperaNativeConfig.configureStreamingInlinePulls0(int)"),
                Map.entry("request.defaultJsonContentType",
                        "VesperaNativeConfig.configureDefaultJsonContentType0(boolean)"),
                Map.entry("direct.stash.maxEntries", "VesperaNativeConfig.configureDirectStashMaxEntries0(long)"),
                Map.entry("direct.stash.maxBytes", "VesperaNativeConfig.configureDirectStashMaxBytes0(long)"),
                Map.entry("direct.stash.ttlMillis", "VesperaNativeConfig.configureDirectStashTtlMillis0(long)"))),
                hooks);
    }

    /** What nobody configured costs a start no call into the library (and never fixes a setting). */
    @Test
    void onlyConfiguredValuesAreHandedOver() {
        List<Long> handedOver = new ArrayList<>();
        VesperaNativeConfig.Knob knob = new VesperaNativeConfig.Knob("test.knob", "vespera.test.handover", -1,
                value -> handedOver.add(value));
        try {
            knob.applyResolved();
            System.setProperty(knob.property, "-1");
            knob.applyResolved();
            System.setProperty(knob.property, "64MiB");
            knob.applyResolved();
            assertEquals(List.of(), handedOver);
            System.setProperty(knob.property, "0");
            knob.applyResolved();
            assertEquals(List.of(0L), handedOver);
        } finally {
            System.clearProperty(knob.property);
        }
    }

    @Test
    void aValueAppliedAfterInitCountsAsExplicitlyConfigured() {
        VesperaNativeConfig.Knob knob = new VesperaNativeConfig.Knob(
                "test.cap", "vespera.test.round6.cap", -1, value -> true);
        assertFalse(knob.explicitlyConfigured());
        // init(...) already loaded the library: applied directly, never pending.
        assertTrue(knob.set(512L * 1024 * 1024, true));
        assertTrue(knob.explicitlyConfigured(),
                "a programmatic configureLimits after init must not be overridden by Spring's default");
        assertTrue(knob.enforcesAtMost(1024L * 1024 * 1024));

        VesperaNativeConfig.Knob rejected = new VesperaNativeConfig.Knob(
                "test.cap", "vespera.test.round6.cap", -1, value -> false);
        assertFalse(rejected.set(5, true));
        assertFalse(rejected.explicitlyConfigured(), "a value the native side refused is not configured");
        assertTrue(rejected.set(-1, true), "unset sentinel: no-op");
        assertFalse(rejected.explicitlyConfigured());
    }

    @Test
    void shutdownTimeoutIsClampedInsteadOfOverflowing() {
        assertEquals(0, VesperaNativeShutdown.timeoutMillis(java.time.Duration.ofSeconds(-1)));
        assertEquals(1500, VesperaNativeShutdown.timeoutMillis(java.time.Duration.ofMillis(1500)));
        assertEquals(Long.MAX_VALUE, VesperaNativeShutdown.timeoutMillis(
                java.time.temporal.ChronoUnit.FOREVER.getDuration()));
        assertEquals(Long.MAX_VALUE, VesperaNativeShutdown.timeoutMillis(
                java.time.Duration.ofSeconds(Long.MAX_VALUE / 1000 + 1)));
    }

    @Test
    void defaultJsonContentTypeKnobReadsABooleanPropertyAndIsPendingBeforeInit() {
        org.junit.jupiter.api.Assumptions.assumeFalse(NativeConfigReset.nativeLoaded(),
                "pending values exist only before the library loads");
        VesperaNativeConfig.Knob knob = VesperaNativeConfig.DEFAULT_JSON_CONTENT_TYPE;
        assertEquals("vespera.request.defaultJsonContentType", knob.property);
        assertTrue(knob.isUnset(-1));
        assertFalse(knob.isUnset(0), "0 = false is a real value");
        String previous = System.getProperty(knob.property);
        try {
            System.clearProperty(knob.property);
            assertEquals(-1, knob.resolve(), "unset: the Rust env var / default applies");
            System.setProperty(knob.property, " FALSE ");
            assertEquals(0, knob.resolve());
            System.setProperty(knob.property, "true");
            assertEquals(1, knob.resolve());
            System.setProperty(knob.property, "nope");
            assertEquals(-1, knob.resolve(), "malformed: warned, falls back to unset");

            // Programmatic value before init: pending, beats the property.
            assertTrue(VesperaBridge.configureDefaultJsonContentType(false));
            assertEquals(0, knob.resolve());
            assertTrue(VesperaBridge.configureDefaultJsonContentType(true));
            assertEquals(1, knob.resolve());
            assertTrue(knob.explicitlyConfigured());

            // Missing native hook: reported as not applied, never thrown.
            assertFalse(knob.apply(0, null));
        } finally {
            knob.clearPendingForTest();
            if (previous == null) {
                System.clearProperty(knob.property);
            } else {
                System.setProperty(knob.property, previous);
            }
        }
    }

    @Test
    void inlinePullsKnobKeepsZeroAsAValueAndClampsToTheRustRange() {
        VesperaNativeConfig.Knob knob = VesperaNativeConfig.STREAMING_INLINE_PULLS;
        assertEquals("vespera.streaming.inlinePulls", knob.property);
        assertTrue(knob.isUnset(-1), "negative = untouched");
        assertFalse(knob.isUnset(0), "0 = inline reads off, a real value");
        // Mirrors the Rust clamp (vespera_inprocess::set_streaming_inline_pulls, 0..=4096).
        assertEquals(0, knob.clamped(-5));
        assertEquals(4096, knob.clamped(1_000_000));
        assertEquals(3, knob.clamped(3));
        String previous = System.getProperty(knob.property);
        try {
            System.setProperty(knob.property, "0");
            assertEquals(0, knob.resolve());
            System.setProperty(knob.property, "0x10");
            assertEquals(16, knob.resolve(), "hex prefix accepted like the other integer knobs");
            System.clearProperty(knob.property);
            assertEquals(-1, knob.resolve(), "unset: the Rust env var / default (3) applies");
            // Missing native hook: reported as not applied, never thrown.
            assertFalse(knob.apply(8, value -> VesperaNativeConfig.configureStreamingInlinePulls0((int) value)));
        } finally {
            if (previous == null) {
                System.clearProperty(knob.property);
            } else {
                System.setProperty(knob.property, previous);
            }
        }
    }

    @Test
    void inlinePullsProgrammaticValueIsPendingBeforeInit() {
        org.junit.jupiter.api.Assumptions.assumeFalse(NativeConfigReset.nativeLoaded(),
                "pending values exist only before the library loads");
        VesperaNativeConfig.Knob knob = VesperaNativeConfig.STREAMING_INLINE_PULLS;
        try {
            assertTrue(VesperaBridge.configureStreamingInlinePulls(0));
            assertEquals(0, knob.resolve(), "programmatic 0 beats the property and the env default");
            assertTrue(VesperaBridge.configureStreamingInlinePulls(-1));
            assertEquals(0, knob.resolve(), "the unset value never shadows a stored one");
            assertTrue(knob.explicitlyConfigured());
        } finally {
            knob.clearPendingForTest();
        }
    }

    @Test
    void requestProducerKnobUsesTheStreamingProperty() {
        VesperaNativeConfig.Knob knob = VesperaNativeConfig.MAX_REQUEST_PRODUCERS;
        assertEquals("vespera.streaming.maxRequestProducers", knob.property);
        assertTrue(knob.isUnset(-1));
        assertFalse(knob.isUnset(0), "0 = unlimited is a real value");
        String previous = System.getProperty(knob.property);
        try {
            System.setProperty(knob.property, "8");
            assertEquals(8, knob.resolve());
            // Missing native hook: reported as not applied, never thrown.
            assertFalse(knob.apply(8, VesperaNativeConfig::configureMaxRequestProducers0));
        } finally {
            if (previous == null) {
                System.clearProperty(knob.property);
            } else {
                System.setProperty(knob.property, previous);
            }
        }
    }
}
