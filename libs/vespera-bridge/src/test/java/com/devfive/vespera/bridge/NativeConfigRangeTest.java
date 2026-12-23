package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.LoaderTestSupport.warningsDuring;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.io.InputStream;
import java.net.URL;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import org.junit.jupiter.api.Test;

/**
 * The DIRECT stash knobs are clamped by the native side; a value outside the range must be
 * reported, and the IDE metadata must state the real ranges.
 */
class NativeConfigRangeTest {

    private static VesperaNativeConfig.Knob knob(List<Long> handedOver, long min, long max) {
        return new VesperaNativeConfig.Knob("test.ranged", "vespera.test.ranged", -1, value -> {
            handedOver.add(value);
            return true;
        }).range(min, max);
    }

    @Test
    void aValueOutsideTheRangeIsHandedOverButReported() throws Exception {
        List<Long> handedOver = new ArrayList<>();
        VesperaNativeConfig.Knob ttl = knob(handedOver, 100, 600_000);

        List<String> low = warningsDuring(() -> assertTrue(ttl.set(5, true)));
        assertEquals(1, low.size(), low.toString());
        assertTrue(low.get(0).contains("test.ranged=5") && low.get(0).contains("100..600000")
                && low.get(0).contains("100 is used") && low.get(0).contains("vespera.test.ranged"), low.get(0));
        assertTrue(ttl.enforcesAtMost(100), "the value in effect is the clamped one");

        List<String> high = warningsDuring(() -> assertTrue(ttl.set(3_600_000, true)));
        assertEquals(1, high.size(), high.toString());
        assertTrue(high.get(0).contains("600000 is used"), high.get(0));
        // The native clamp stays the authority: the requested value still crosses JNI.
        assertEquals(List.of(5L, 3_600_000L), handedOver);
    }

    @Test
    void valuesInsideTheRangeAndUnsetOrRefusedValuesAreNotReportedAsClamped() throws Exception {
        List<Long> handedOver = new ArrayList<>();
        VesperaNativeConfig.Knob ttl = knob(handedOver, 100, 600_000);
        assertEquals(List.of(), warningsDuring(() -> {
            assertTrue(ttl.set(100, true));
            assertTrue(ttl.set(600_000, true));
            assertTrue(ttl.set(30_000, true));
            assertTrue(ttl.set(-1, true), "unset: never applied");
            ttl.applyResolved();
        }));
        assertEquals(List.of(100L, 600_000L, 30_000L, -1L), handedOver);

        // Refused by the native side (already fixed): the "not applied" warning, not a clamp one.
        VesperaNativeConfig.Knob fixed = new VesperaNativeConfig.Knob(
                "test.ranged", "vespera.test.ranged", -1, value -> false).range(100, 600_000);
        List<String> refused = warningsDuring(() -> assertFalse(fixed.set(5, true)));
        assertEquals(1, refused.size(), refused.toString());
        assertTrue(refused.get(0).contains("was not applied"), refused.get(0));
    }

    @Test
    void aClampedSystemPropertyIsReportedAtInit() throws Exception {
        String property = "vespera.test.ranged.init";
        List<Long> handedOver = new ArrayList<>();
        VesperaNativeConfig.Knob entries = new VesperaNativeConfig.Knob("test.entries", property, -1, value -> {
            handedOver.add(value);
            return true;
        }).range(1, 1L << 20);
        try {
            System.setProperty(property, "0");
            List<String> warnings = warningsDuring(entries::applyResolved);
            assertEquals(1, warnings.size(), warnings.toString());
            assertTrue(warnings.get(0).contains("test.entries=0") && warnings.get(0).contains("1 is used")
                    && warnings.get(0).contains(property), warnings.get(0));
        } finally {
            System.clearProperty(property);
        }
    }

    /** The streaming pair has one native hook, so it is no {@link VesperaNativeConfig.Knob}. */
    @Test
    void aClampedStreamingValueIsReportedToo() throws Exception {
        List<String> clamped = warningsDuring(() -> assertTrue(
                VesperaNativeConfig.configureStreamingIfSupported(1024, 5000, (chunk, capacity) -> true)));
        assertEquals(2, clamped.size(), clamped.toString());
        assertTrue(clamped.get(0).contains("streaming.chunkBytes=1024") && clamped.get(0).contains("4096 is used")
                && clamped.get(0).contains("vespera.streaming.chunkBytes"), clamped.get(0));
        assertTrue(clamped.get(1).contains("streaming.channelCapacity=5000")
                && clamped.get(1).contains("1024 is used"), clamped.get(1));

        assertEquals(List.of(), warningsDuring(() -> {
            VesperaNativeConfig.configureStreamingIfSupported(0, 0, (chunk, capacity) -> true); // not configured
            VesperaNativeConfig.configureStreamingIfSupported(4096, 1024, (chunk, capacity) -> true);
            VesperaNativeConfig.configureStreamingIfSupported(8 << 20, 1, (chunk, capacity) -> true);
        }));
    }

    /** The declared ranges are the Rust ones (crates/vespera_inprocess/src/config/direct_stash.rs, ...). */
    @Test
    void theKnobsDeclareTheNativeRanges() {
        assertEquals(1, VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.clamped(0));
        assertEquals(1 << 20, VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.clamped(Long.MAX_VALUE));
        assertEquals(4096, VesperaNativeConfig.DIRECT_STASH_MAX_ENTRIES.clamped(4096));
        assertEquals(1, VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.clamped(0));
        assertEquals(Long.MAX_VALUE, VesperaNativeConfig.DIRECT_STASH_MAX_BYTES.clamped(Long.MAX_VALUE));
        assertEquals(100, VesperaNativeConfig.DIRECT_STASH_TTL_MILLIS.clamped(1));
        assertEquals(600_000, VesperaNativeConfig.DIRECT_STASH_TTL_MILLIS.clamped(Long.MAX_VALUE));
        // Runtime, deadline and admission knobs (runtime.rs, config/limits.rs, runtime/in_flight.rs).
        assertEquals(1024, VesperaNativeConfig.RUNTIME_WORKER_THREADS.clamped(5000));
        assertEquals(8192, VesperaNativeConfig.RUNTIME_MAX_BLOCKING_THREADS.clamped(10_000));
        assertEquals(Duration.ofDays(30).toMillis(),
                VesperaNativeConfig.DISPATCH_TIMEOUT_MILLIS.clamped(Duration.ofDays(31).toMillis()));
        assertEquals(1 << 24, VesperaNativeConfig.ASYNC_MAX_IN_FLIGHT.clamped(Integer.MAX_VALUE));
        assertEquals(1 << 20, VesperaNativeConfig.MAX_REQUEST_PRODUCERS.clamped(Integer.MAX_VALUE));
        for (VesperaNativeConfig.Knob knob : new VesperaNativeConfig.Knob[] {
                VesperaNativeConfig.DISPATCH_TIMEOUT_MILLIS, VesperaNativeConfig.ASYNC_MAX_IN_FLIGHT,
                VesperaNativeConfig.MAX_REQUEST_PRODUCERS}) {
            assertEquals(0, knob.clamped(0), "0 = off / unlimited: " + knob.label);
        }
        // A knob without a declared range is never clamped.
        assertEquals(Long.MAX_VALUE, VesperaNativeConfig.MAX_REQUEST_BYTES.clamped(Long.MAX_VALUE));
        assertEquals(0, VesperaNativeConfig.MAX_REQUEST_BYTES.clamped(0));
    }

    @Test
    void ideMetadataStatesTheRangesAndWhatHappensOutsideThem() throws Exception {
        JsonNode properties = null;
        for (URL url : Collections.list(NativeConfigRangeTest.class.getClassLoader()
                .getResources("META-INF/spring-configuration-metadata.json"))) {
            try (InputStream in = url.openStream()) {
                JsonNode root = new ObjectMapper().readTree(in);
                if (root.toString().contains("vespera.bridge.native.direct-stash-ttl")) {
                    properties = root.path("properties");
                }
            }
        }
        String entries = description(properties, "vespera.bridge.native.direct-stash-max-entries");
        String bytes = description(properties, "vespera.bridge.native.direct-stash-max-bytes");
        String ttl = description(properties, "vespera.bridge.native.direct-stash-ttl");
        assertTrue(entries.contains("1 to 1048576") && entries.contains("WARNING"), entries);
        assertTrue(bytes.contains("at least 1"), bytes);
        assertTrue(ttl.contains("100 ms to 10 min") && ttl.contains("WARNING"), ttl);
        for (String text : new String[] {entries, bytes, ttl}) {
            assertFalse(text.contains("{@"), "no raw javadoc tags in IDE text: " + text);
        }
    }

    private static String description(JsonNode properties, String name) {
        for (JsonNode property : properties) {
            if (name.equals(property.path("name").asText())) {
                assertEquals(name.endsWith("ttl") ? "java.time.Duration"
                        : name.endsWith("bytes") ? "java.lang.Long" : "java.lang.Integer",
                        property.path("type").asText(), "the processor's type survives the merge");
                return property.path("description").asText();
            }
        }
        throw new AssertionError(name + " is not documented");
    }
}
