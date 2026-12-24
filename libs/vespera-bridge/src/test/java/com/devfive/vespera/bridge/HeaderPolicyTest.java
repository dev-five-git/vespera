package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Random;
import java.util.Set;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;

class HeaderPolicyTest {

    @Test
    void responseHeaderClassifierCoversEverySpecialCaseCaseInsensitively() {
        for (String name : new String[] {
                "TE", "Trailer", "Upgrade", "Connection", "Keep-Alive",
                "Transfer-Encoding", "Proxy-Authenticate", "Proxy-Authorization"
        }) {
            assertTrue(HeaderPolicy.isHopByHopResponseHeader(name), name);
            assertTrue(HeaderPolicy.isHopByHopResponseHeader(name.toLowerCase()), name);
        }

        assertFalse(HeaderPolicy.isHopByHopResponseHeader("Host"));
        assertFalse(HeaderPolicy.isHopByHopResponseHeader("Content-Length"));
        assertFalse(HeaderPolicy.isHopByHopResponseHeader("x-application-header"));
        assertTrue(HeaderPolicy.isContentLengthHeader("CONTENT-LENGTH"));
        assertFalse(HeaderPolicy.isContentLengthHeader("Content-Type"));
    }

    @Test
    void responseAccumulatorDropsStaticDynamicAndProxyOwnedHeaders() {
        HeaderPolicy.ResponseHeaderAccumulator accumulator =
                new HeaderPolicy.ResponseHeaderAccumulator();
        accumulator.accept("Connection", " X-Debug , x-secret");
        accumulator.accept("connection", "X-Second-Hop");
        accumulator.accept("X-Debug", "drop-one");
        accumulator.accept("x-secret", "drop-two");
        accumulator.accept("X-Second-Hop", "drop-three");
        accumulator.accept("Transfer-Encoding", "chunked");
        accumulator.accept("Content-Length", "999");
        accumulator.accept("Host", "upstream.example");
        accumulator.accept("Set-Cookie", "a=1");
        accumulator.accept("Set-Cookie", "b=2");

        MockHttpServletResponse response = new MockHttpServletResponse();
        HeaderPolicy.addServletResponseHeaders(response, accumulator);

        assertFalse(response.containsHeader("Connection"));
        assertFalse(response.containsHeader("X-Debug"));
        assertFalse(response.containsHeader("x-secret"));
        assertFalse(response.containsHeader("X-Second-Hop"));
        assertFalse(response.containsHeader("Transfer-Encoding"));
        assertFalse(response.containsHeader("Content-Length"));
        assertEquals("upstream.example", response.getHeader("Host"));
        assertEquals(List.of("a=1", "b=2"), response.getHeaders("Set-Cookie"));

        assertEquals(9, accumulator.size(), "content-length is parsed, not stored");
        assertEquals("Connection", accumulator.name(0));
        assertEquals(" X-Debug , x-secret", accumulator.value(0));
        assertTrue(HeaderPolicy.isConnectionNominatedHeader("X-DEBUG", accumulator.connectionTokens));
        assertFalse(HeaderPolicy.isConnectionNominatedHeader("X-Other", accumulator.connectionTokens));
        assertFalse(HeaderPolicy.isConnectionNominatedHeader("X-Debug", null));
    }

    @Test
    void connectionTokenParserTrimsAndKeepsEveryNominatedName() {
        Set<String> existing = new HashSet<>(Set.of("existing"));
        Set<String> parsed = HeaderPolicy.addConnectionTokens(
                existing,
                "\t Foo \t, ,BAR," + "X".repeat(129) + "," + "Y".repeat(128));

        assertSame(existing, parsed);
        assertTrue(parsed.containsAll(Set.of("existing", "foo", "bar", "y".repeat(128))));
        // Long names are nominated too: a cap would forward the header they name.
        assertTrue(parsed.contains("x".repeat(129)));
        assertNull(HeaderPolicy.addConnectionTokens(null, ""));
        assertNull(HeaderPolicy.addConnectionTokens(null, " \t ,\t"));

        // Nominations past the 33rd token are honoured, not silently dropped:
        // the last one must still keep its header out of the forwarded set.
        StringBuilder many = new StringBuilder();
        for (int i = 0; i < 40; i++) {
            if (i > 0) {
                many.append(',');
            }
            many.append("Token").append(i);
        }
        many.append(",x-internal-hop");
        Set<String> all = HeaderPolicy.addConnectionTokens(null, many.toString());
        assertEquals(41, all.size());
        assertTrue(all.contains("token39"));
        assertTrue(HeaderPolicy.isConnectionNominatedHeader("X-Internal-Hop", all));
    }

    @Test
    void requestHeadersForwardEndToEndHeadersAndDropAllHopHeaders() {
        List<String> names = new ArrayList<>(List.of(
                "Host", "Content-Type", "Content-Length", "Accept", "Accept-Encoding",
                "Accept-Language", "Authorization", "Connection", "Cookie", "User-Agent",
                "Referer", "Origin", "Cache-Control", "If-None-Match", "If-Modified-Since",
                "X-Forwarded-For", "X-Forwarded-Host", "X-Forwarded-Proto", "X-Request-Id",
                "X-Vespera-App", "X-CuStOm", "already-lower",
                "TE", "Trailer", "Upgrade", "Keep-Alive", "Transfer-Encoding",
                "Proxy-Authenticate", "Proxy-Authorization", "X-Dynamic-Hop"));
        ScriptedRequest request = new ScriptedRequest(names);
        for (String name : names) {
            request.values(name, name + "-value");
        }
        request.values("Connection", "X-Dynamic-Hop");

        Map<String, String> headers = HeaderPolicy.collectHeaders(request);

        for (String expected : List.of(
                "host", "content-type", "content-length", "accept", "accept-encoding",
                "accept-language", "authorization", "cookie", "user-agent", "referer",
                "origin", "cache-control", "if-none-match", "if-modified-since",
                "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto", "x-request-id",
                "x-vespera-app", "x-custom", "already-lower")) {
            assertTrue(headers.containsKey(expected), expected);
        }
        for (String dropped : List.of(
                "connection", "te", "trailer", "upgrade", "keep-alive",
                "transfer-encoding", "proxy-authenticate", "proxy-authorization",
                "x-dynamic-hop")) {
            assertFalse(headers.containsKey(dropped), dropped);
        }
    }

    @Test
    void duplicateRawNamesMergeCaseInsensitivelyWithCorrectSeparators() {
        ScriptedRequest request = new ScriptedRequest(List.of(
                "h0", "h1", "h2", "h3", "h4", "h5", "h6", "h7",
                "X-Ninth", "x-ninth", "Cookie", "cookie"));
        for (int i = 0; i < 8; i++) {
            request.values("h" + i, "v" + i);
        }
        request.values("X-Ninth", "left");
        request.values("x-ninth", "right");
        request.values("Cookie", "a=1");
        request.values("cookie", "b=2");

        Map<String, String> headers = HeaderPolicy.collectHeaders(request);

        assertEquals("left, right", headers.get("x-ninth"));
        assertEquals("a=1; b=2", headers.get("cookie"));
        for (int i = 0; i < 8; i++) {
            assertEquals("v" + i, headers.get("h" + i));
        }
    }

    /**
     * A spec-conforming request ({@code getHeaders} is case-insensitive, as
     * in {@link MockHttpServletRequest}) whose wrapper lists a header under
     * a second spelling and another name twice: each value is forwarded once.
     */
    @Test
    void caseInsensitiveGetHeadersIsNotMergedTwice() {
        MockHttpServletRequest request = new MockHttpServletRequest() {
            @Override
            public Enumeration<String> getHeaderNames() {
                return Collections.enumeration(List.of(
                        "x-tenant", "X-Tenant", "X-Trace", "x-TRACE", "Accept", "Accept"));
            }
        };
        request.addHeader("x-tenant", "client");
        request.addHeader("x-tenant", "added");
        request.addHeader("X-Trace", "a");
        request.addHeader("X-Trace", "b");
        request.addHeader("Accept", "text/html");

        Map<String, String> headers = HeaderPolicy.collectHeaders(request);

        assertEquals("client, added", headers.get("x-tenant"));
        assertEquals("a, b", headers.get("x-trace"));
        assertEquals("text/html", headers.get("accept"));
    }

    @Test
    void duplicateWithinTheLinearScanWindowTakesMergedPath() {
        ScriptedRequest request = new ScriptedRequest(List.of("Accept", "accept"));
        request.values("Accept", "text/html");
        request.values("accept", "application/json");

        assertEquals("text/html, application/json",
                HeaderPolicy.collectHeaders(request).get("accept"));
    }

    /**
     * A duplicate of every recorded slot is found: with
     * {@code DUPLICATE_SCAN_LIMIT - 1} names before it the duplicate is the
     * last one the linear scan checks (every scanned slot), with
     * {@code DUPLICATE_SCAN_LIMIT} names it is the first one checked against
     * the set seeded from all of them.
     */
    @Test
    void duplicateDetectionRecognizesEveryRecordedSlot() {
        for (int recorded : new int[] {HeaderPolicy.DUPLICATE_SCAN_LIMIT - 1, HeaderPolicy.DUPLICATE_SCAN_LIMIT}) {
            for (int duplicateIndex = 0; duplicateIndex < recorded; duplicateIndex++) {
                List<String> names = new ArrayList<>();
                for (int i = 0; i < recorded; i++) {
                    names.add("X-H" + i);
                }
                names.add("x-h" + duplicateIndex);
                ScriptedRequest request = new ScriptedRequest(names);
                for (String name : names) {
                    request.values(name, name);
                }

                Map<String, String> headers = HeaderPolicy.collectHeaders(request);
                assertEquals("X-H" + duplicateIndex + ", x-h" + duplicateIndex,
                        headers.get("x-h" + duplicateIndex),
                        recorded + " names, duplicate of slot " + duplicateIndex);
                assertEquals(recorded, headers.size());
            }
        }
    }

    /**
     * Past the linear-scan window duplicates are found through a set, both
     * against the scanned names and among later ones; a request without a
     * duplicate enumerates getHeaderNames() once and keeps its order.
     */
    @Test
    void manyHeadersAreEnumeratedOnceAndDuplicatesStillMerge() {
        int many = HeaderPolicy.DUPLICATE_SCAN_LIMIT + 24;
        List<String> names = new ArrayList<>();
        for (int i = 0; i < many; i++) {
            names.add("X-H" + i);
        }
        ScriptedRequest plain = new ScriptedRequest(names);
        for (String name : names) {
            plain.values(name, name);
        }
        Map<String, String> headers = HeaderPolicy.collectHeaders(plain);
        assertEquals(1, plain.nameEnumerations, "one getHeaderNames() enumeration");
        assertEquals(many, headers.size());
        List<String> keys = new ArrayList<>(headers.keySet());
        for (int i = 0; i < many; i++) {
            assertEquals("x-h" + i, keys.get(i));
            assertEquals("X-H" + i, headers.get("x-h" + i));
        }

        for (int duplicateOf : new int[] {3, HeaderPolicy.DUPLICATE_SCAN_LIMIT + 9}) {
            List<String> withDup = new ArrayList<>(names);
            withDup.add("x-h" + duplicateOf);
            ScriptedRequest request = new ScriptedRequest(withDup);
            for (String name : withDup) {
                request.values(name, name);
            }
            assertEquals("X-H" + duplicateOf + ", x-h" + duplicateOf,
                    HeaderPolicy.collectHeaders(request).get("x-h" + duplicateOf));
        }
    }

    /**
     * Every spelling is lower-cased exactly (ASCII letters only), whichever
     * table answers, and an uncommon one ({@code X-Amzn-Trace-Id}) is copied
     * once: a later request's own copy of the name gets the same string.
     */
    @Test
    void everySpellingIsLowerCasedExactlyAndAnUncommonOneIsCopiedOnce() {
        String characters = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.!#$%&'*+^`|~";
        Random random = new Random(20261224);
        for (int i = 0; i < 20_000; i++) {
            StringBuilder made = new StringBuilder();
            for (int n = 1 + random.nextInt(i % 8 == 0 ? 90 : 24); n > 0; n--) {
                made.append(characters.charAt(random.nextInt(characters.length())));
            }
            String name = made.toString();
            String expected = name.toLowerCase(Locale.ROOT);
            String lower = HeaderPolicy.canonicalLowerHeaderName(name);
            assertEquals(expected, lower);
            String again = HeaderPolicy.canonicalLowerHeaderName(new String(name));
            assertEquals(expected, again);
            if (!expected.equals(name) && name.length() <= HeaderPolicy.LEARNED_MAX_LENGTH) {
                assertSame(lower, again, name);
            }
        }
        for (String[] spelling : new String[][] {
            {"X-Amzn-Trace-Id", "x-amzn-trace-id"}, {"x-AMZN-Trace-ID", "x-amzn-trace-id"},
            {"X-[\\]", "x-[\\]"}, {"X-{|}", "x-{|}"}, {"X-\u00c4", "x-\u00c4"}, {"X-\u00e4", "x-\u00e4"}}) {
            for (int i = 0; i < 2; i++) {
                assertEquals(spelling[1], HeaderPolicy.canonicalLowerHeaderName(new String(spelling[0])));
            }
        }
    }

    /** The canonical-name fast path lower-cases exactly like the ASCII fallback. */
    @Test
    void commonBrowserHeaderNamesAreLowerCased() {
        List<String> names = List.of("X-Forwarded-Port", "Sec-Fetch-Site", "Sec-Fetch-Mode",
                "Sec-Fetch-Dest", "Sec-Fetch-User", "Sec-Ch-Ua", "Sec-Ch-Ua-Mobile",
                "Sec-Ch-Ua-Platform", "Upgrade-Insecure-Requests", "Pragma", "Priority",
                "Traceparent", "Tracestate", "If-Match", "Range");
        ScriptedRequest request = new ScriptedRequest(names);
        for (String name : names) {
            request.values(name, name);
        }
        Map<String, String> headers = HeaderPolicy.collectHeaders(request);
        for (String name : names) {
            assertEquals(name, headers.get(name.toLowerCase(java.util.Locale.ROOT)), name);
        }
        assertEquals(names.size(), headers.size());
    }

    @Test
    void mergedPathStillFiltersStaticAndConnectionNominatedHeaders() {
        ScriptedRequest request = new ScriptedRequest(List.of(
                "Accept", "accept", "Connection", "TE", "X-Hop"));
        request.values("Accept", "text/html");
        request.values("accept", "application/json");
        request.values("Connection", "X-Hop");
        request.values("TE", "trailers");
        request.values("X-Hop", "secret");

        Map<String, String> headers = HeaderPolicy.collectHeaders(request);

        assertEquals(Map.of("accept", "text/html, application/json"), headers);
    }

    @Test
    void threeValuesExerciseRepeatedJoinLoop() {
        ScriptedRequest request = new ScriptedRequest(List.of("Accept"));
        request.values("Accept", "text/html", "application/json", "text/plain");

        assertEquals("text/html, application/json, text/plain",
                HeaderPolicy.collectHeaders(request).get("accept"));
    }

    /**
     * Pins the documented trade-off in {@code forEachMergedRequestHeader}: two
     * spellings of one header whose getHeaders answers are identical are merged
     * once. A conforming container answers every spelling with the same full
     * list, so this is the common case; a case-sensitive container's identical
     * per-spelling values are the accepted loss.
     */
    @Test
    void identicalAnswersUnderTwoSpellingsAreForwardedOnce() {
        ScriptedRequest sameAnswer = new ScriptedRequest(List.of("X-Dup", "x-dup"), null);
        sameAnswer.values("X-Dup", "v");
        sameAnswer.values("x-dup", "v");
        assertEquals(Map.of("x-dup", "v"), HeaderPolicy.collectHeaders(sameAnswer));
    }

    @Test
    void nonConformantServletEnumerationsAreHandledWithoutNulls() {
        ScriptedRequest noNames = new ScriptedRequest((List<String>) null);
        assertTrue(HeaderPolicy.collectHeaders(noNames).isEmpty());

        // Without a duplicate name getHeaderNames() is enumerated once: a
        // second call (null here) is never made.
        ScriptedRequest namesDisappear =
                new ScriptedRequest(List.of("X-One"), null).nullConnectionHeaders();
        namesDisappear.values("X-One", "one");
        assertEquals(Map.of("x-one", "one"), HeaderPolicy.collectHeaders(namesDisappear));
        assertEquals(1, namesDisappear.nameEnumerations);

        // A duplicate sends the merge fallback, which reuses the names the first
        // pass read: the second getHeaderNames() (null here) is never called, so
        // the duplicate and every unrelated header keep being forwarded.
        ScriptedRequest mergedNamesDisappear =
                new ScriptedRequest(List.of("X-One", "x-one", "Authorization"), null);
        mergedNamesDisappear.values("X-One", "one");
        mergedNamesDisappear.values("x-one", "two");
        mergedNamesDisappear.values("Authorization", "Bearer t");
        assertEquals(Map.of("x-one", "one, two", "authorization", "Bearer t"),
                HeaderPolicy.collectHeaders(mergedNamesDisappear));
        assertEquals(1, mergedNamesDisappear.nameEnumerations);

        // Headers listed before the duplicate survive the same fallback.
        ScriptedRequest headerBeforeDuplicate =
                new ScriptedRequest(List.of("Accept", "X-One", "x-one"), null);
        headerBeforeDuplicate.values("Accept", "text/plain");
        headerBeforeDuplicate.values("X-One", "one");
        headerBeforeDuplicate.values("x-one", "two");
        assertEquals(Map.of("accept", "text/plain", "x-one", "one, two"),
                HeaderPolicy.collectHeaders(headerBeforeDuplicate));

        ScriptedRequest missingValues =
                new ScriptedRequest(List.of("X-Fallback", "X-Empty"));
        missingValues.nullValues("X-Fallback").fallback("X-Fallback", "fallback");
        missingValues.emptyValues("X-Empty");
        Map<String, String> headers = HeaderPolicy.collectHeaders(missingValues);
        assertEquals("fallback", headers.get("x-fallback"));
        assertEquals("", headers.get("x-empty"));
    }

    private static final class ScriptedRequest extends MockHttpServletRequest {
        private final List<List<String>> nameCalls;
        private final Map<String, List<String>> values = new LinkedHashMap<>();
        private final Set<String> nullValues = new HashSet<>();
        private final Set<String> emptyValues = new HashSet<>();
        private final Map<String, String> fallbacks = new HashMap<>();
        private int nameCall;
        /** Every getHeaderNames() call, also past the scripted lists ({@link #nameCall} stops there). */
        private int nameEnumerations;
        private boolean nullConnectionHeaders;

        @SafeVarargs
        ScriptedRequest(List<String>... nameCalls) {
            super("GET", "/x");
            this.nameCalls = new ArrayList<>(Arrays.asList(nameCalls));
        }

        ScriptedRequest values(String name, String... headerValues) {
            values.put(name, List.of(headerValues));
            return this;
        }

        ScriptedRequest nullValues(String name) {
            nullValues.add(name);
            return this;
        }

        ScriptedRequest emptyValues(String name) {
            emptyValues.add(name);
            return this;
        }

        ScriptedRequest fallback(String name, String value) {
            fallbacks.put(name, value);
            return this;
        }

        ScriptedRequest nullConnectionHeaders() {
            nullConnectionHeaders = true;
            return this;
        }

        @Override
        public Enumeration<String> getHeaderNames() {
            nameEnumerations++;
            List<String> names = nameCall < nameCalls.size()
                    ? nameCalls.get(nameCall++)
                    : nameCalls.get(nameCalls.size() - 1);
            return names == null ? null : Collections.enumeration(names);
        }

        @Override
        public Enumeration<String> getHeaders(String name) {
            if (nullConnectionHeaders && name.equalsIgnoreCase("Connection")) {
                return null;
            }
            if (nullValues.contains(name)) {
                return null;
            }
            if (emptyValues.contains(name)) {
                return Collections.emptyEnumeration();
            }
            List<String> exact = values.get(name);
            if (exact != null) {
                return Collections.enumeration(exact);
            }
            if (name.equalsIgnoreCase("Connection")) {
                List<String> connections = new ArrayList<>();
                values.forEach((key, entryValues) -> {
                    if (key.equalsIgnoreCase("Connection")) {
                        connections.addAll(entryValues);
                    }
                });
                return Collections.enumeration(connections);
            }
            return Collections.emptyEnumeration();
        }

        @Override
        public String getHeader(String name) {
            return fallbacks.get(name);
        }
    }
}
