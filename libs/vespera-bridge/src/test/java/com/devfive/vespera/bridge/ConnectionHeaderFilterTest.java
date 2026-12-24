package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import jakarta.servlet.http.HttpServletRequest;

import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Random;
import java.util.Set;

import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;

/**
 * The request-header filter reads {@code Connection} during its one name
 * enumeration and filters nominated names at emit time. The forwarded set must
 * be IDENTICAL to the previous algorithm (all {@code Connection} values read
 * up front, nominated names skipped while enumerating) for every input: this
 * table pins tricky shapes against a verbatim copy of that algorithm, on a
 * spec-conforming (case-insensitive) request and on a container that lists and
 * answers every spelling separately.
 */
class ConnectionHeaderFilterTest {

    /** {@code {name, value}} rows of one request, in listing order. */
    private static final String[][][] CASES = {
        {{"Host", "h"}, {"Connection", "keep-alive"}, {"Accept", "*/*"}},
        {{"Connection", "Keep-Alive"}, {"X-Foo", "1"}},
        {{"X-Foo", "1"}, {"Connection", "keep-alive, X-Foo"}, {"Accept", "a"}},
        {{"Connection", "X-Foo"}, {"X-Foo", "1"}, {"X-Bar", "2"}},
        {{"Connection", "close"}, {"Connection", "X-A , x-b"}, {"X-A", "1"}, {"x-b", "2"}, {"X-C", "3"}},
        {{"CONNECTION", "X-Up"}, {"x-up", "1"}, {"X-Down", "2"}},
        {{"connection", "x-lower"}, {"X-Lower", "1"}},
        {{"Connection", "\"x-q\""}, {"x-q", "kept: a quoted token is not a name"}},
        {{"Connection", ", ,"}, {"Connection", ""}, {"X-Empty", "1"}},
        {{"Connection", "TE, Upgrade, Transfer-Encoding, Keep-Alive"}, {"TE", "trailers"},
            {"Upgrade", "h2c"}, {"X-Plain", "1"}},
        {{"Content-Length", "5"}, {"Connection", "content-length"}, {"Content-Type", "text/plain"}},
        {{"Connection", "close"}, {"close", "named close"}, {"X-Ok", "1"}},
        {{"Connection", "\tX-Tab\t,  x-space  "}, {"x-tab", "1"}, {"X-Space", "2"}, {"X-Keep", "3"}},
        {{"Cookie", "a=1"}, {"Connection", "x-dup"}, {"X-Dup", "1"}, {"x-dup", "2"}, {"cookie", "b=2"}},
        {{"Connection", "x-dup"}, {"X-Dup", "1"}, {"Accept", "a"}, {"accept", "b"}, {"x-dup", "2"}},
        {{"Connection", "Cookie"}, {"Cookie", "a=1"}, {"cookie", "b=2"}, {"X-Last", "1"}},
        {{"Keep-Alive", "timeout=5"}, {"Proxy-Authorization", "x"}, {"Trailer", "x"}, {"X-Only", "1"}},
        {{"Connection", "X-AAA, x-aaa, X-aAa"}, {"x-aaa", "1"}, {"X-Bbb", "2"}},
    };

    private static final String[] POOL = {"Accept", "Cookie", "Connection", "Content-Length", "X-Forwarded-For",
        "Keep-Alive", "TE", "Host"};

    /** Up to the scan window, past it (overflow set), with the nominated name first or last. */
    private static List<String[][]> allCases() {
        List<String[][]> cases = new ArrayList<>(List.of(CASES));
        for (int fillers : new int[] {40, HeaderPolicy.DUPLICATE_SCAN_LIMIT, HeaderPolicy.DUPLICATE_SCAN_LIMIT + 24}) {
            List<String[]> first = new ArrayList<>();
            List<String[]> last = new ArrayList<>();
            first.add(new String[] {"X-Early", "1"});
            for (int i = 0; i < fillers; i++) {
                first.add(new String[] {"X-Filler-" + i, "v"});
                last.add(new String[] {"X-Filler-" + i, "v"});
            }
            first.add(new String[] {"Connection", "x-early, x-late"});
            last.add(new String[] {"Connection", "x-early, x-late"});
            first.add(new String[] {"X-Late", "2"});
            last.add(new String[] {"X-Late", "2"});
            last.add(new String[] {"x-filler-3", "dup"});
            cases.add(first.toArray(String[][]::new));
            cases.add(last.toArray(String[][]::new));
        }
        // Any number of names (below and past the window), any of them repeated in any spelling.
        Random random = new Random(20261224);
        for (int n = 0; n < 400; n++) {
            String[][] rows = new String[random.nextInt(n % 4 == 0 ? 2 * HeaderPolicy.DUPLICATE_SCAN_LIMIT : 24)][];
            int distinct = 1 + random.nextInt(4 * rows.length + 4);
            for (int i = 0; i < rows.length; i++) {
                String name = POOL[random.nextInt(POOL.length)];
                if (random.nextInt(4) != 0) {
                    name = "X-" + Integer.toString(random.nextInt(distinct) * 7919, 36);
                }
                name = switch (random.nextInt(4)) {
                    case 0 -> name.toLowerCase(Locale.ROOT);
                    case 1 -> name.toUpperCase(Locale.ROOT);
                    default -> name;
                };
                String value = name.equalsIgnoreCase("connection") && i > 0
                        ? rows[random.nextInt(i)][0] + ", keep-alive" : "v" + random.nextInt(3);
                rows[i] = new String[] {name, value};
            }
            cases.add(rows);
        }
        return cases;
    }

    @Test
    void forwardedSetMatchesTheUpFrontConnectionAlgorithmOnEveryInput() {
        for (String[][] rows : allCases()) {
            for (HttpServletRequest request : new HttpServletRequest[] {conforming(rows), caseSensitive(rows)}) {
                Map<String, String> expected = previousAlgorithm(request);
                String label = describe(rows) + " on " + request.getClass().getSimpleName();

                Map<String, String> viaDefault = new LinkedHashMap<>();
                HeaderPolicy.forEachRequestHeader(request, (k, v) -> assertNull(viaDefault.put(k, v), label));
                assertEquals(expected, viaDefault, label);
                assertEquals(new ArrayList<>(expected.keySet()), new ArrayList<>(viaDefault.keySet()), label);

                // A small borrowed scratch grows, and comes back with no request data in it.
                Map<String, String> viaScratch = new LinkedHashMap<>();
                String[] used = HeaderPolicy.forEachRequestHeader(request, viaScratch::put, new String[2]);
                assertEquals(expected, viaScratch, label);
                for (String entry : used) {
                    assertNull(entry, "scratch nulled: " + label);
                }
                assertEquals(expected, HeaderPolicy.collectHeaders(request), label);
            }
        }
    }

    // ── the previous algorithm, verbatim in behaviour ─────────────────────

    private static Map<String, String> previousAlgorithm(HttpServletRequest request) {
        Set<String> tokens = null;
        Enumeration<String> connections = request.getHeaders("Connection");
        while (connections != null && connections.hasMoreElements()) {
            tokens = previousTokens(tokens, connections.nextElement());
        }
        Map<String, String> merged = new LinkedHashMap<>();
        Map<String, String> firstAnswer = new LinkedHashMap<>();
        Set<String> readRaw = new HashSet<>();
        for (String name : Collections.list(request.getHeaderNames())) {
            String lower = name.toLowerCase(Locale.ROOT);
            if (HeaderPolicy.isHopByHopResponseHeader(lower) || (tokens != null && tokens.contains(lower))
                    || !readRaw.add(name)) {
                continue;
            }
            String value = String.join(lower.equals("cookie") ? "; " : ", ",
                    Collections.list(request.getHeaders(name)));
            String first = firstAnswer.putIfAbsent(lower, value);
            if (first == null || !first.equals(value)) {
                merged.merge(lower, value, (l, r) -> l + (lower.equals("cookie") ? "; " : ", ") + r);
            }
        }
        return merged;
    }

    /** Every non-empty token, trimmed of SP / HTAB and lower-cased (no hop-by-hop skipping). */
    private static Set<String> previousTokens(Set<String> tokens, String value) {
        Set<String> result = tokens;
        for (String part : value.split(",", -1)) {
            String token = part.replaceAll("^[ \t]+|[ \t]+$", "");
            if (!token.isEmpty()) {
                if (result == null) {
                    result = new HashSet<>();
                }
                result.add(token.toLowerCase(Locale.ROOT));
            }
        }
        return result;
    }

    // ── requests ─────────────────────────────────────────────────────────

    private static MockHttpServletRequest conforming(String[][] rows) {
        MockHttpServletRequest request = new MockHttpServletRequest("GET", "/x");
        for (String[] row : rows) {
            request.addHeader(row[0], row[1]);
        }
        return request;
    }

    private static MockHttpServletRequest caseSensitive(String[][] rows) {
        Map<String, List<String>> exact = new LinkedHashMap<>();
        for (String[] row : rows) {
            exact.computeIfAbsent(row[0], n -> new ArrayList<>()).add(row[1]);
        }
        return new MockHttpServletRequest("GET", "/x") {
            @Override
            public Enumeration<String> getHeaderNames() {
                return Collections.enumeration(exact.keySet());
            }

            @Override
            public Enumeration<String> getHeaders(String name) {
                return Collections.enumeration(exact.getOrDefault(name, List.of()));
            }

            @Override
            public String getHeader(String name) {
                List<String> values = exact.get(name);
                return values == null ? null : values.get(0);
            }
        };
    }

    private static String describe(String[][] rows) {
        StringBuilder sb = new StringBuilder();
        for (String[] row : rows) {
            sb.append(row[0]).append('=').append(row[1]).append("; ");
        }
        return sb.toString();
    }
}
