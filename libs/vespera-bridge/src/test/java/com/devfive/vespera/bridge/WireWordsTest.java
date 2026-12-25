package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.util.HexFormat;
import java.util.Random;
import org.junit.jupiter.api.Test;

/** {@link WireWords} against the byte-by-byte loops it replaces, over arrays that end where the range ends. */
class WireWordsTest {

    /** What stops a scan, its neighbours in the word arithmetic, and plain bytes. */
    private static final byte[] BYTES =
            "\"\\\"\\#]!\u0000\u001F\u007F\u0080\u00FF }a".getBytes(StandardCharsets.ISO_8859_1);

    @Test
    void theScansStopWhereTheLoopStops() {
        Random rnd = new Random(WireJsonOracle.SEED);
        for (int i = 0; i < 300_000; i++) {
            byte[] b = new byte[rnd.nextInt(36)];
            for (int k = 0; k < b.length; k++) {
                b[k] = rnd.nextInt(6) == 0 ? BYTES[rnd.nextInt(BYTES.length)] : (byte) ('a' + rnd.nextInt(26));
            }
            int from = rnd.nextInt(b.length + 1);
            int to = from + rnd.nextInt(b.length - from + 1);
            int verbatim = from;
            while (verbatim < to && b[verbatim] >= ' ' && b[verbatim] != '"' && b[verbatim] != '\\') {
                verbatim++;
            }
            int plain = from;
            while (plain < to && b[plain] >= 0 && b[plain] != '"' && b[plain] != '\\') {
                plain++;
            }
            String at = HexFormat.of().formatHex(b) + " [" + from + ", " + to + ")";
            assertEquals(verbatim, WireWords.verbatimEnd(b, from, to), at);
            assertEquals(plain, WireWords.plainEnd(b, from, to), at);
            if (to - from >= 8) {
                boolean word = plain >= from + 8;
                assertEquals(word, WireWords.isPlain(ByteBuffer.wrap(b).getLong(from)), at);
                assertEquals(word, WireWords.isPlain(ByteBuffer.wrap(b).order(ByteOrder.LITTLE_ENDIAN).getLong(from)), at);
            }
        }
    }

    /** The word arithmetic misses no byte, and what one borrows from the next invents no hit. */
    @Test
    void everyPairOfBytesIsTakenForWhatItIs() {
        for (int pair = 0; pair < 1 << 16; pair++) {
            byte[] b = "aaaaaaaaaaaaaaaa".getBytes(StandardCharsets.US_ASCII);
            int at = pair % 7;
            b[at] = (byte) (pair >> 8);
            b[at + 1] = (byte) pair;
            int plain = 0;
            while (plain < 16 && b[plain] >= 0 && b[plain] != '"' && b[plain] != '\\') {
                plain++;
            }
            int verbatim = 0;
            while (verbatim < plain && b[verbatim] >= ' ') {
                verbatim++;
            }
            assertEquals(plain, WireWords.plainEnd(b, 0, 16));
            assertEquals(verbatim, WireWords.verbatimEnd(b, 0, 16));
            assertEquals(plain == 16, WireWords.isPlain(ByteBuffer.wrap(b).getLong(0)));
            // The word that ends a string may begin before it: the first byte
            // of the pair is not looked at, nor does it hide the second.
            byte next = b[at + 1];
            assertEquals(next >= ' ' && next != '"' && next != '\\' ? 8 : at + 1, WireWords.verbatimEnd(b, at + 1, 8));
        }
    }

    @Test
    void aLiteralIsHeldOnlyWhenEveryByteIsTheSame() {
        byte[] text = "0123456789abcdefghijklmnopqrstuvwxyzABCDEF".getBytes(StandardCharsets.US_ASCII);
        for (int length = 0; length <= text.length; length++) {
            byte[] literal = java.util.Arrays.copyOf(text, length);
            assertTrue(WireWords.holds(literal.clone(), 0, literal));
            byte[] b = new byte[3 + length];
            System.arraycopy(literal, 0, b, 3, length);
            assertTrue(WireWords.holds(b, 3, literal));
            for (int k = 3; k < b.length; k++) {
                b[k] ^= 0x20;
                assertFalse(WireWords.holds(b, 3, literal), length + " bytes, differing at " + (k - 3));
                b[k] ^= 0x20;
            }
        }
    }

    @Test
    void theOpeningIsExactlyTheOneRustWrites() {
        byte[] opening = "{\"v\":1,\"status\":207,\"headers\":{".getBytes(StandardCharsets.US_ASCII);
        assertEquals(WireWords.OPENING_LENGTH, opening.length);
        assertEquals(0, WireWords.openedStatus(opening, 0, opening.length - 1), "cut off");
        for (int status = 0; status <= 999; status++) {
            byte[] b = opening.clone();
            System.arraycopy(String.format("%03d", status).getBytes(StandardCharsets.US_ASCII), 0, b, 16, 3);
            assertEquals(status >= 100 ? status : 0, WireWords.openedStatus(b, 0, b.length));
        }
        for (int k = 0; k < opening.length; k++) {
            for (int value = 0; value < 256; value++) {
                boolean digit = k >= 16 && k <= 18 && value >= '0' && value <= '9';
                if (value != opening[k] && !digit) {
                    byte[] b = opening.clone();
                    b[k] = (byte) value;
                    assertEquals(0, WireWords.openedStatus(b, 0, b.length), "byte " + k + " = " + value);
                }
            }
        }
    }

    @Test
    void theClosingIsExactlyTheUnflaggedOneRustWrites() {
        for (String version : new String[] {"", "1", "0.10.1", "0.10.1-rc.1+build.5"}) {
            byte[] closing = (",\"metadata\":{\"version\":\"" + version + "\"}}").getBytes(StandardCharsets.US_ASCII);
            assertTrue(WireWords.closesUnflagged(closing, 0, closing.length), version);
            for (int cut = 0; cut < closing.length; cut++) {
                assertFalse(WireWords.closesUnflagged(closing, 0, cut), "cut off at " + cut);
            }
            byte[] longer = java.util.Arrays.copyOf(closing, closing.length + 1);
            longer[closing.length] = '}';
            assertTrue(WireWords.closesUnflagged(longer, 0, closing.length));
            assertFalse(WireWords.closesUnflagged(longer, 0, longer.length), "one byte more");
            for (int k = 0; k < closing.length; k++) {
                boolean inVersion = k >= 24 && k < 24 + version.length();
                for (int value = 0; value < 256; value++) {
                    byte[] b = closing.clone();
                    b[k] = (byte) value;
                    boolean same = value == closing[k];
                    boolean plain = value < 0x80 && value != '"' && value != '\\';
                    assertEquals(same || inVersion && plain, WireWords.closesUnflagged(b, 0, b.length),
                            "byte " + k + " = " + value);
                }
            }
        }
    }

    @Test
    void latin1IsEveryCharUpToU00FF() {
        assertTrue(WireWords.isLatin1(""));
        assertTrue(WireWords.isLatin1("\u0000 ~\u007F\u0080\u00FF"));
        for (String wide : new String[] {"\u0100", "\u0141", "\uD800", "\uDC00", "\uD83D\uDE00", "\uFFFF"}) {
            assertFalse(WireWords.isLatin1(wide));
            assertFalse(WireWords.isLatin1("abc" + wide));
            assertFalse(WireWords.isLatin1(wide + "abc"));
        }
    }

    @Test
    void latin1IsToldFromACopyOfTheCharsToo() {
        for (int size : new int[] {1, 2, 7, 8, 64}) {
            char[] scratch = new char[size];
            assertTrue(WireWords.isLatin1("", scratch));
            for (int n = 1; n <= 3 * size + 1; n++) {
                String latin = "\u00FF".repeat(n);
                assertTrue(WireWords.isLatin1(latin, scratch), size + " chars at a time, " + n);
                for (int at = 0; at < n; at++) {
                    for (String wide : new String[] {"\u0100", "\uD800", "\uFF00"}) {
                        String text = latin.substring(0, at) + wide + latin.substring(at + 1);
                        assertFalse(WireWords.isLatin1(text, scratch), size + " chars at a time, wide at " + at);
                    }
                }
            }
        }
    }
}
