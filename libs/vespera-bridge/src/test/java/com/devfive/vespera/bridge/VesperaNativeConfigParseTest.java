package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;

/**
 * Source of truth for the integer system-property rule that the demo apps'
 * E2E tests copy ({@code NonHeaderStreamingE2ETest.parseBridgeInteger},
 * {@code ReactiveProxyE2ETest.parseBridgeInteger}): the demos keep their
 * copies for their assertions, and these tests pin the real
 * {@link VesperaNativeConfig} behaviour those copies must match.
 */
@ExtendWith(NativeConfigReset.class)
class VesperaNativeConfigParseTest {

    private static final String PROPERTY = "vespera.test.parseIntegerProperty";

    @AfterEach
    void clearProperty() {
        System.clearProperty(PROPERTY);
    }

    @Test
    void decimalWithAnOptionalSign() {
        assertEquals(42, VesperaNativeConfig.parseIntegerProperty("42"));
        assertEquals(42, VesperaNativeConfig.parseIntegerProperty("+42"));
        assertEquals(-42, VesperaNativeConfig.parseIntegerProperty("-42"));
    }

    @Test
    void aLeadingZeroIsDecimalNotOctal() {
        // Long.decode would read 0100 as octal (64) and reject 0524288.
        assertEquals(100, VesperaNativeConfig.parseIntegerProperty("0100"));
        assertEquals(524288, VesperaNativeConfig.parseIntegerProperty("0524288"));
        assertEquals(1000000, VesperaNativeConfig.parseIntegerProperty("01000000"));
    }

    @Test
    void hexadecimalWithPrefixAndOptionalSign() {
        assertEquals(16, VesperaNativeConfig.parseIntegerProperty("0x10"));
        assertEquals(16, VesperaNativeConfig.parseIntegerProperty("0X10"));
        assertEquals(255, VesperaNativeConfig.parseIntegerProperty("#ff"));
        assertEquals(-16, VesperaNativeConfig.parseIntegerProperty("-0x10"));
        assertEquals(16, VesperaNativeConfig.parseIntegerProperty("+#10"));
    }

    @Test
    void aSignAfterTheRadixPrefixOrAnyJunkIsRejected() {
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty("0x-1"));
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty("+-1"));
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty("64MiB"));
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty("1_000"));
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty(""));
        assertThrows(NumberFormatException.class, () -> VesperaNativeConfig.parseIntegerProperty("-"));
    }

    @Test
    void longPropertyTrimsWhitespaceAndFallsBackWhenUnsetOrMalformed() {
        assertEquals(99, VesperaNativeConfig.longProperty(PROPERTY, 99), "unset: fallback");

        System.setProperty(PROPERTY, "  42  ");
        assertEquals(42, VesperaNativeConfig.longProperty(PROPERTY, 99));

        System.setProperty(PROPERTY, "+0100");
        assertEquals(100, VesperaNativeConfig.longProperty(PROPERTY, 99));

        System.setProperty(PROPERTY, "64MiB");
        assertEquals(99, VesperaNativeConfig.longProperty(PROPERTY, 99));
    }

    /**
     * The words of the environment variable (crates/vespera_inprocess/src/config/content_type.rs)
     * and of a Spring property: {@code =0} must not fall back to the default {@code true}.
     */
    @Test
    void booleanPropertyTakesTheWordsOfTheOtherLayers() {
        assertEquals(-1, VesperaNativeConfig.booleanProperty(PROPERTY, -1), "unset: fallback");
        for (String on : new String[] {"true", "1", "yes", "on", " ON ", "True"}) {
            System.setProperty(PROPERTY, on);
            assertEquals(1, VesperaNativeConfig.booleanProperty(PROPERTY, -1), on);
        }
        for (String off : new String[] {"false", "0", "no", "off", " Off", "FALSE"}) {
            System.setProperty(PROPERTY, off);
            assertEquals(0, VesperaNativeConfig.booleanProperty(PROPERTY, -1), off);
        }
        for (String malformed : new String[] {"", "yes please", "2", "nope"}) {
            System.setProperty(PROPERTY, malformed);
            assertEquals(-1, VesperaNativeConfig.booleanProperty(PROPERTY, -1), malformed);
        }
    }

    /**
     * {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} counts for exactly the
     * values the native side takes: an unsigned integer with optional spaces
     * around it. It reports anything else and goes on with its 256 MiB
     * default, so the bridge's own cap must still be handed over.
     */
    @Test
    void theResponseCapVariableCountsWhenTheNativeSideTakesIt() {
        VesperaNativeConfig.Knob cap = VesperaNativeConfig.MAX_BUFFERED_RESPONSE_BYTES;
        long bridgeCap = VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES;
        for (String ignored : new String[] {null, "", "  ", "64MiB", "-1", "1_000", "1e6"}) {
            NativeConfigReset.clearAll();
            assertEquals(VesperaNativeConfig.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                    VesperaNativeConfig.bufferedResponseCap(name -> ignored), ignored);
            new VesperaBridgeProperties.Native().apply(bridgeCap, name -> ignored);
            assertEquals(bridgeCap, cap.resolve(), "handed over in place of " + ignored);
        }
        for (String taken : new String[] {"0", " 1000 ", "+5", "18446744073709551615"}) {
            NativeConfigReset.clearAll();
            new VesperaBridgeProperties.Native().apply(bridgeCap, name -> taken);
            assertEquals(cap.unset, cap.resolve(), "left to the variable: " + taken);
        }
        assertEquals(1000, VesperaNativeConfig.bufferedResponseCap(name -> " 1000 "));
        assertEquals(Long.MAX_VALUE, VesperaNativeConfig.bufferedResponseCap(name -> "18446744073709551615"));
    }

    @Test
    void aPendingValueWinsOverTheSystemProperty() {
        System.setProperty(PROPERTY, "7");
        assertEquals(3, VesperaNativeConfig.pendingOrProperty(3, PROPERTY));
        assertEquals(7, VesperaNativeConfig.pendingOrProperty(null, PROPERTY));
    }
}
