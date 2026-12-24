package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletResponse;

import java.util.ArrayList;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.BiConsumer;

/**
 * Request and response header filtering for the proxy.
 *
 * <p>Trust model for {@code X-Forwarded-For}, {@code X-Forwarded-Host},
 * {@code X-Forwarded-Proto} and {@code X-Forwarded-Port}: they are ordinary
 * request headers and are forwarded to Rust verbatim, so they are
 * <em>client-controlled</em> unless the host strips or rewrites them before the
 * proxy runs (for example Spring's {@code ForwardedHeaderFilter} or
 * {@code server.forward-headers-strategy}, or the load balancer). The proxy's
 * own, trusted view of the caller is the {@code remote_addr} and {@code scheme}
 * wire fields, which come from the servlet / reactive request, not from these
 * headers. Rust handlers should therefore take the client address from
 * {@code ConnectInfo<SocketAddr>} and the scheme from {@code Extension<http::uri::Scheme>}, and treat
 * the forwarded headers as hints only. This class does not change behaviour
 * based on them.
 */
final class HeaderPolicy {
    private HeaderPolicy() {}

    /**
     * Pure hop-by-hop response headers the proxy must NOT forward verbatim from
     * the Rust wire response. Forwarding a handler-supplied (or malicious
     * native) {@code transfer-encoding} / {@code connection} desynchronises
     * framing at the servlet container or a downstream proxy (e.g. a wire
     * {@code transfer-encoding: chunked} on a response the container frames with
     * {@code Content-Length}). These are connection-scoped per RFC 9110 and are
     * never legitimately emitted by an application handler.
     *
     * <p>{@code content-length} is not hop-by-hop by RFC semantics, but it is
     * proxy-owned in this servlet bridge: buffered/direct responses set the
     * exact bytes they write, streaming responses let the servlet container
     * frame the body, and {@code HEAD} responses re-advertise the Rust-declared
     * value (see {@link ResponseHeaderAccumulator#declaredContentLength()}).
     *
     * <p>Names are compared case-insensitively against the canonical lowercase
     * form the wire header carries.
     */
    static boolean isHopByHopResponseHeader(String name) {
        return isHopByHop(name, 0, name.length());
    }

    /** {@link #isHopByHopResponseHeader} for {@code s[start, end)} (no substring). */
    private static boolean isHopByHop(String s, int start, int end) {
        return switch (end - start) {
            case 2 -> s.regionMatches(true, start, "te", 0, 2);
            case 7 -> s.regionMatches(true, start, "trailer", 0, 7)
                    || s.regionMatches(true, start, "upgrade", 0, 7);
            case 10 -> s.regionMatches(true, start, "connection", 0, 10)
                    || s.regionMatches(true, start, "keep-alive", 0, 10);
            case 17 -> s.regionMatches(true, start, "transfer-encoding", 0, 17);
            case 18 -> s.regionMatches(true, start, "proxy-authenticate", 0, 18);
            case 19 -> s.regionMatches(true, start, "proxy-authorization", 0, 19);
            default -> false;
        };
    }

    /**
     * Apply a Rust wire response header to the servlet response, dropping the
     * hop-by-hop / framing headers the proxy owns ({@link #isHopByHopResponseHeader}).
     * A {@link ProxyServletResponse} adopts the accumulator's arrays as its
     * record of the headers it wrote (no copy); a pooled accumulator gets them
     * back when the request ends ({@link ProxyServletResponse#returnWrittenStorage()}).
     */
    static void addServletResponseHeaders(
            HttpServletResponse response, ResponseHeaderAccumulator headers) {
        int n = headers.count;
        if (n == 0) {
            return;
        }
        String[] names = headers.names;
        String[] values = headers.values;
        if (response instanceof ProxyServletResponse proxied) {
            headers.arraysAdopted = proxied.adoptWrittenStorage(
                    names, values, headers.pooled ? headers : null);
            if (headers.arraysAdopted) {
                // Only then: arrays lent earlier in this request (a first
                // header) come back with the count of THAT adoption.
                headers.adoptedCount = n;
            }
        }
        Set<String> tokens = headers.connectionTokens;
        for (int i = 0; i < n; i++) {
            // Both read before addHeader: an adopting wrapper records entry i at
            // an index <= i of these same arrays.
            String name = names[i];
            String value = values[i];
            addServletResponseHeader(response, name, value, tokens);
        }
    }

    static void addServletResponseHeader(
            HttpServletResponse response, String name, String value, Set<String> connectionTokens) {
        if (!isHopByHopResponseHeader(name)
                && !isContentLengthHeader(name)
                && !isConnectionNominatedHeader(name, connectionTokens)) {
            response.addHeader(name, value);
        }
    }

    static boolean isConnectionNominatedHeader(String name, Set<String> connectionTokens) {
        return connectionTokens != null && connectionTokens.contains(canonicalLowerHeaderName(name));
    }

    /**
     * The Rust response headers of one wire header, as two parallel arrays
     * ({@link #name(int)} / {@link #value(int)}, {@link #size()} entries) plus
     * the facts the proxy derives from them. {@code content-length} is not
     * stored: every consumer drops it (proxy-owned framing), so only its
     * parsed value is kept ({@link #declaredContentLength()}).
     */
    static final class ResponseHeaderAccumulator implements BiConsumer<String, String>,
            WireHeaderSinks.FlagSink, WireHeaderSinks.ContentLengthSink {
        private static final String[] NONE = new String[0];
        String[] names = NONE;
        String[] values = NONE;
        int count;
        Set<String> connectionTokens;
        /** Wire status, filled in by the caller once the header is parsed. */
        int status = 500;
        /** Whether the wire metadata flagged a caught Rust panic. */
        boolean panicked;
        /** Whether the wire metadata flagged {@code handler_ran} (the handler ran, its response was lost). */
        boolean handlerRan;
        /** -1 = absent, -2 = present but invalid/conflicting, else the value. */
        private long declaredContentLength = -1;

        /** Whether a {@link ProxyServletResponse} adopted {@link #names} / {@link #values}. */
        private boolean arraysAdopted;
        /** {@link #count} when a response last adopted the arrays: the slots this accumulator had filled. */
        private int adoptedCount;
        /** Whether this accumulator lives in a {@link BridgeThreadState} ({@link #borrow}). */
        private boolean pooled;

        /** {@code state}'s pooled accumulator (lent until {@link #giveBack}), or a new one. */
        static ResponseHeaderAccumulator borrow(BridgeThreadState state) {
            if (state.accumulator instanceof ResponseHeaderAccumulator pooled) {
                state.accumulator = null;
                return pooled;
            }
            ResponseHeaderAccumulator fresh = new ResponseHeaderAccumulator();
            fresh.pooled = true;
            return fresh;
        }

        /**
         * Arrays a response adopted come back at the end of its request
         * (whatever it recorded in them): cleared and kept for the next request,
         * unless this accumulator already has arrays again or they grew large.
         */
        void takeBack(String[] returnedNames, String[] returnedValues, int used) {
            if (names != NONE || count != 0 || returnedNames.length > 64
                    || returnedNames.length != returnedValues.length) {
                return;
            }
            // Every slot that can hold a string, not only the `used` entries
            // the response recorded: a header that was replayed but not
            // recorded (hop-by-hop, a claimed request-id echo, a dropped CORS
            // copy) leaves its name and value in a slot past them, and those
            // strings must not stay on the thread after the request. Pooled
            // arrays are all null when lent, this accumulator filled the
            // first `adoptedCount` slots and the response records at or
            // below `used`: nothing lies beyond the larger of the two, so the
            // rest of a large array (kept from one response with many
            // headers) is not cleared again for every request.
            int dirty = Math.min(returnedNames.length, Math.max(used, adoptedCount));
            java.util.Arrays.fill(returnedNames, 0, dirty, null);
            java.util.Arrays.fill(returnedValues, 0, dirty, null);
            names = returnedNames;
            values = returnedValues;
        }

        /**
         * Reset and return this accumulator to {@code state}'s pool: arrays a
         * response adopted are with that response until its request ends
         * ({@link #takeBack}), others are cleared (no response data is
         * retained) and kept unless they grew large.
         */
        void giveBack(BridgeThreadState state) {
            if (arraysAdopted || names.length > 64) {
                names = NONE;
                values = NONE;
            } else {
                java.util.Arrays.fill(names, 0, count, null);
                java.util.Arrays.fill(values, 0, count, null);
            }
            arraysAdopted = false;
            count = 0;
            connectionTokens = null;
            status = 500;
            panicked = false;
            handlerRan = false;
            declaredContentLength = -1;
            state.accumulator = this;
        }

        @Override
        public void markPanicked() {
            panicked = true;
        }

        @Override
        public void markHandlerRan() {
            handlerRan = true;
        }

        int size() {
            return count;
        }

        String name(int index) {
            return names[index];
        }

        String value(int index) {
            return values[index];
        }

        @Override
        public void accept(String name, String value) {
            if (isContentLengthHeader(name)) {
                acceptContentLength(parseContentLength(value));
                return;
            }
            if (count == names.length) {
                int cap = Math.max(8, count * 2);
                names = java.util.Arrays.copyOf(names, cap);
                values = java.util.Arrays.copyOf(values, cap);
            }
            names[count] = name;
            values[count] = value;
            count++;
            if (name.length() == 10 && name.regionMatches(true, 0, "connection", 0, 10)) {
                connectionTokens = addConnectionTokens(connectionTokens, value);
            }
        }

        /** A {@code content-length} value, already parsed ({@code -1} when malformed). */
        @Override
        public void acceptContentLength(long parsed) {
            if (declaredContentLength != -2) {
                declaredContentLength =
                        parsed < 0 || (declaredContentLength >= 0 && declaredContentLength != parsed)
                                ? -2 : parsed;
            }
        }

        /**
         * The {@code content-length} the Rust response declared, or {@code -1}
         * when absent, malformed, or repeated with conflicting values. The
         * header itself is never forwarded (proxy-owned framing); this value
         * lets a {@code HEAD} response advertise the GET-equivalent
         * representation length axum computed while sending an empty body.
         */
        long declaredContentLength() {
            return Math.max(-1, declaredContentLength);
        }
    }

    /**
     * Parse a {@code Content-Length} field value: optional surrounding
     * whitespace around 1–18 ASCII digits (so it cannot overflow a
     * {@code long}). Anything else — signs, lists, empty — returns {@code -1}.
     */
    static long parseContentLength(String value) {
        return WireHeaderStringSupport.parseContentLength(value);
    }

    /**
     * Adds the field names a {@code Connection} value nominates (RFC 9110
     * section 7.6.1: each of them is hop-by-hop for this message). Every
     * non-empty token is kept, however many there are and however long: a
     * capped list would forward the nominated headers past the cap, so the
     * header value itself is the bound (the container limits request headers,
     * the wire header limit bounds responses). Tokens naming a hop-by-hop
     * header are skipped: every caller drops those headers anyway, so
     * {@code Connection: keep-alive} allocates nothing.
     */
    static Set<String> addConnectionTokens(Set<String> tokens, String value) {
        int start = 0;
        int len = value.length();
        Set<String> result = tokens;
        while (start < len) {
            int comma = value.indexOf(',', start);
            int end = comma >= 0 ? comma : len;
            int tokenStart = trimHttpWhitespaceStart(value, start, end);
            int tokenEnd = trimHttpWhitespaceEnd(value, tokenStart, end);
            if (tokenStart < tokenEnd && !isHopByHop(value, tokenStart, tokenEnd)) {
                if (result == null) {
                    result = new HashSet<>(4);
                }
                result.add(lowerCaseToken(value, tokenStart, tokenEnd));
            }
            if (comma < 0) {
                break;
            }
            start = comma + 1;
        }
        return result;
    }

    /** {@code value[start, end)} lower-cased; {@code value} itself when it is the whole, already lower-case value. */
    private static String lowerCaseToken(String value, int start, int end) {
        for (int i = start; i < end; i++) {
            char c = value.charAt(i);
            if (c >= 'A' && c <= 'Z') {
                return toLowerCaseAscii(value, start, end);
            }
        }
        return start == 0 && end == value.length() ? value : value.substring(start, end);
    }

    private static int trimHttpWhitespaceStart(String value, int start, int end) {
        int p = start;
        while (p < end && isHttpWhitespace(value.charAt(p))) {
            p++;
        }
        return p;
    }

    private static int trimHttpWhitespaceEnd(String value, int start, int end) {
        int p = end;
        while (p > start && isHttpWhitespace(value.charAt(p - 1))) {
            p--;
        }
        return p;
    }

    private static boolean isHttpWhitespace(char c) {
        return c == ' ' || c == '\t';
    }

    static boolean isContentLengthHeader(String name) {
        return name.length() == 14 && name.regionMatches(true, 0, "content-length", 0, 14);
    }

    // Package-private (not private) so unit tests can verify duplicate-header
    // joining (B4) with MockHttpServletRequest.
    static Map<String, String> collectHeaders(HttpServletRequest request) {
        // Pre-size for a typical request header count so the common case
        // never resizes; keep LinkedHashMap (NOT HashMap) so insertion
        // order — and thus the request header JSON field order — stays
        // deterministic.
        Map<String, String> headers = new LinkedHashMap<>(32);
        forEachRequestHeader(request, headers::put);
        return headers;
    }

    static void forEachRequestHeader(HttpServletRequest request, VesperaBridge.HeaderSink sink) {
        forEachRequestHeader(request, sink, new String[32]);
    }

    /**
     * {@link #forEachRequestHeader(HttpServletRequest, VesperaBridge.HeaderSink)}
     * recording the names in {@code scratch} (an even-length array of at least
     * two entries, typically borrowed per thread). Every entry it writes is
     * nulled again before it returns, so the scratch never keeps request data.
     * Returns the scratch to keep (a grown copy when the request had more names).
     *
     * <p>{@code Connection} is read when its name shows up in the one
     * enumeration (the names are buffered before anything is emitted), and the
     * names it nominates are filtered at emit time, so a nominated header is
     * dropped whether it is listed before or after {@code Connection}.
     */
    static String[] forEachRequestHeader(
            HttpServletRequest request, VesperaBridge.HeaderSink sink, String[] scratch) {
        Enumeration<String> names = request.getHeaderNames();
        // The Servlet spec permits getHeaderNames() to return null when the
        // container disallows header access; treat that as "no headers"
        // rather than letting a NullPointerException turn a recoverable case
        // into an HTTP 500.
        if (names == null) {
            return scratch;
        }
        // One enumeration of getHeaderNames() (Tomcat dedups names
        // case-insensitively on every enumeration, O(n^2)): the forwarded
        // (raw, lower-cased) name pairs are recorded while duplicate
        // lower-cased names are detected, then emitted from the array.
        String[] pairs = scratch;
        int count = 0;
        // One bit per recorded name (nameBit): a name whose bit is not set yet
        // was never recorded, so most names skip the scan below.
        long seenBits = 0;
        Object connectionTokens = null;
        boolean connectionRead = false;
        Set<String> overflowSeen = null;
        try {
            while (names.hasMoreElements()) {
                String name = names.nextElement();
                String lowerName = canonicalLowerHeaderName(name);
                // Hop-by-hop classification is direction-agnostic (RFC 9110
                // 7.6.1), so the request filter reuses the response predicate.
                if (isHopByHopResponseHeader(lowerName)) {
                    if (!connectionRead && lowerName.equals("connection")) {
                        connectionRead = true;
                        connectionTokens = requestConnectionTokens(request);
                    }
                    continue;
                }
                if (count < DUPLICATE_SCAN_LIMIT) {
                    long bit = nameBit(lowerName);
                    for (int i = 1; (seenBits & bit) != 0 && i < 2 * count; i += 2) {
                        if (lowerName.equals(pairs[i])) {
                            forEachMergedRequestHeader(request, sink, pairs, count, name, names,
                                    connectionRead, connectionTokens);
                            return pairs;
                        }
                    }
                    seenBits |= bit;
                } else {
                    if (overflowSeen == null) {
                        overflowSeen = new HashSet<>(2 * count);
                        for (int i = 1; i < 2 * count; i += 2) {
                            overflowSeen.add(pairs[i]);
                        }
                    }
                    if (!overflowSeen.add(lowerName)) {
                        forEachMergedRequestHeader(request, sink, pairs, count, name, names,
                                connectionRead, connectionTokens);
                        return pairs;
                    }
                }
                if (2 * count + 2 > pairs.length) {
                    pairs = java.util.Arrays.copyOf(pairs, Math.max(4, pairs.length * 2));
                }
                pairs[2 * count] = name;
                pairs[2 * count + 1] = lowerName;
                count++;
            }
            for (int i = 0; i < count; i++) {
                String lowerName = pairs[2 * i + 1];
                if (!isNominated(connectionTokens, lowerName)) {
                    sink.put(lowerName, joinHeaderValues(pairs[2 * i], request));
                }
            }
            return pairs;
        } finally {
            java.util.Arrays.fill(pairs, 0, 2 * count, null);
        }
    }

    /**
     * Up to this many forwarded names, duplicates are found by a linear scan
     * (no set). Above what a browser behind a proxy or two sends (20 to 30), and
     * the scan runs only for names whose {@link #nameBit} is taken.
     */
    static final int DUPLICATE_SCAN_LIMIT = 64;

    /**
     * One of 64 bits for {@code lowerName}, from its length and its first and
     * last characters: equal names share it, and it costs no pass over the name
     * (its hash code would, on a container that builds the name per request).
     */
    private static long nameBit(String lowerName) {
        int length = lowerName.length();
        return length == 0 ? 1L
                : 1L << ((length * 31 + lowerName.charAt(0)) * 31 + lowerName.charAt(length - 1));
    }

    /**
     * The duplicate-name fallback of {@link #forEachRequestHeader}. It merges
     * the names the first pass already read ({@code pairs[0..count)}), the name
     * that revealed the duplicate ({@code current}) and the rest of that same
     * enumeration ({@code rest}). It does not call {@code getHeaderNames()}
     * again: a non-conformant container may answer null the second time, which
     * used to drop every request header, not only the duplicated one.
     */
    private static void forEachMergedRequestHeader(
            HttpServletRequest request, VesperaBridge.HeaderSink sink,
            String[] pairs, int count, String current, Enumeration<String> rest,
            boolean connectionRead, Object knownConnectionTokens) {
        Map<String, String> merged = new LinkedHashMap<>(32);
        // What getHeaders returned for the first spelling of each lower-cased
        // name, and every raw name already read. A spec-conforming container
        // (getHeaders is case-insensitive) answers every spelling with ALL
        // values, so a later spelling that repeats the first answer -- or a
        // raw name a wrapper lists twice -- is not merged again; only a
        // case-sensitive container's distinct per-spelling values are joined.
        // Deliberate trade-off: two spellings of one client header that carry
        // the SAME value (a case-sensitive container listing X-Dup and x-dup
        // with "v" each) are forwarded once as "v", because getHeaders alone
        // cannot tell that apart from a conforming container's full answer.
        Map<String, String> firstAnswer = new HashMap<>(8);
        Set<String> readRawNames = new HashSet<>(32);
        List<String> allNames = new ArrayList<>(count + 1 + 32);
        for (int i = 0; i < count; i++) {
            allNames.add(pairs[2 * i]);
        }
        allNames.add(current);
        while (rest.hasMoreElements()) {
            allNames.add(rest.nextElement());
        }
        // A Connection listed before the duplicate was already read (and is
        // not in pairs: hop-by-hop names are never recorded); else look for
        // it among the names read since.
        Object connectionTokens = knownConnectionTokens;
        for (int i = count; !connectionRead && i < allNames.size(); i++) {
            if (canonicalLowerHeaderName(allNames.get(i)).equals("connection")) {
                connectionTokens = requestConnectionTokens(request);
                break;
            }
        }
        for (String name : allNames) {
            String lowerName = canonicalLowerHeaderName(name);
            if (!isHopByHopResponseHeader(lowerName)
                    && !isNominated(connectionTokens, lowerName)
                    && readRawNames.add(name)) {
                String value = joinHeaderValues(name, request);
                String first = firstAnswer.putIfAbsent(lowerName, value);
                if (first == null || !first.equals(value)) {
                    merged.merge(lowerName, value, (left, right) ->
                            left + (lowerName.equals("cookie") ? "; " : ", ") + right);
                }
            }
        }
        merged.forEach(sink::put);
    }

    /**
     * The names the request's {@code Connection} values nominate, as
     * {@code null} (none), one {@link String}, or a {@link Set}: what
     * {@link #addConnectionTokens} collects, minus the tokens that name
     * hop-by-hop headers (dropped anyway). {@code Connection: keep-alive} /
     * {@code close}-free requests therefore allocate nothing.
     */
    private static Object requestConnectionTokens(HttpServletRequest request) {
        Enumeration<String> values = request.getHeaders("Connection");
        if (values == null) {
            return null;
        }
        Object tokens = null;
        while (values.hasMoreElements()) {
            String value = values.nextElement();
            if (value != null) {
                tokens = addRequestTokens(tokens, value);
            }
        }
        return tokens;
    }

    /** Whether {@code lowerName} is among {@code tokens} ({@code null} / {@link String} / {@link Set}). */
    static boolean isNominated(Object tokens, String lowerName) {
        if (tokens == null) {
            return false;
        }
        if (tokens instanceof String single) {
            return single.equals(lowerName);
        }
        @SuppressWarnings("unchecked")
        Set<String> set = (Set<String>) tokens;
        return set.contains(lowerName);
    }

    /** Adds the forwardable names {@code value} nominates to {@code tokens} (see {@link #requestConnectionTokens}). */
    private static Object addRequestTokens(Object tokens, String value) {
        int start = 0;
        int len = value.length();
        Object result = tokens;
        while (start < len) {
            int comma = value.indexOf(',', start);
            int end = comma >= 0 ? comma : len;
            int tokenStart = trimHttpWhitespaceStart(value, start, end);
            int tokenEnd = trimHttpWhitespaceEnd(value, tokenStart, end);
            if (tokenStart < tokenEnd && !isHopByHop(value, tokenStart, tokenEnd)) {
                String token = lowerCaseToken(value, tokenStart, tokenEnd);
                if (result == null) {
                    result = token;
                } else if (result instanceof String single) {
                    if (!single.equals(token)) {
                        Set<String> set = new HashSet<>(4);
                        set.add(single);
                        set.add(token);
                        result = set;
                    }
                } else {
                    @SuppressWarnings("unchecked")
                    Set<String> set = (Set<String>) result;
                    set.add(token);
                }
            }
            if (comma < 0) {
                break;
            }
            start = comma + 1;
        }
        return result;
    }

    /**
     * Combine every value of a repeated request header so duplicates are
     * not silently dropped before Rust sees them (the prior
     * {@code request.getHeader(name)} returned only the first value).
     *
     * <p>The single-value case — the overwhelming majority of headers —
     * returns the lone value with no allocation.  Multiple same-name
     * values are combined per RFC 7230 §3.2.2 with {@code ", "}, except
     * {@code Cookie}, whose values themselves contain commas and must be
     * joined with {@code "; "} per RFC 6265bis §5.4 so the Rust cookie
     * parser still receives a valid cookie string.
     */
    private static String joinHeaderValues(String name, HttpServletRequest request) {
        Enumeration<String> values = request.getHeaders(name);
        if (values == null || !values.hasMoreElements()) {
            // A non-conformant container can return an empty getHeaders(name)
            // AND a null getHeader(name) for a name that getHeaderNames()
            // listed; coalesce to "" so a null never reaches the wire-header
            // JSON encoder (VesperaWireCodec.writeJsonString) and NPEs there.
            String value = request.getHeader(name);
            return value != null ? value : "";
        }
        String first = values.nextElement();
        if (!values.hasMoreElements()) {
            return first;
        }
        String separator = name.equalsIgnoreCase("cookie") ? "; " : ", ";
        StringBuilder sb = new StringBuilder(first);
        do {
            sb.append(separator).append(values.nextElement());
        } while (values.hasMoreElements());
        return sb.toString();
    }

    /**
     * Lowercase an HTTP header name (ASCII per RFC 9110 §5.1) without
     * allocating per request: a name that is lower-case already (HTTP/2, or
     * Tomcat 10.1, which lower-cases names itself) is returned as it is,
     * without looking it up; the common HTTP/1.1 spellings map to literals; any
     * other spelling ({@code X-Amzn-Trace-Id}, {@code CF-Connecting-IP}) is
     * lower-cased once and then remembered ({@link #learnedLowerHeaderName}).
     */
    static String canonicalLowerHeaderName(String name) {
        for (int i = 0; i < name.length(); i++) {
            char c = name.charAt(i);
            if (c >= 'A' && c <= 'Z') {
                String known = knownLowerHeaderName(name);
                return known != null ? known : learnedLowerHeaderName(name);
            }
        }
        return name;
    }

    /** Lower-cased spellings of uncommon header names; a power of two. */
    private static final String[] LEARNED = new String[128];

    /** Longest name {@link #LEARNED} keeps: bounds what clients can make it hold (names only, never values). */
    static final int LEARNED_MAX_LENGTH = 64;

    /**
     * {@link #toLowerCaseAscii} of a whole name, remembered in a small fixed
     * table: a name has two slots, and a third name on the same two replaces
     * the second one, so a client sending made-up names can only bring back the
     * copy per request. Read and written without synchronisation: a
     * {@code String} is safe to publish that way, and every hit is compared
     * with the name it is used for.
     */
    private static String learnedLowerHeaderName(String name) {
        // Already computed (and kept in the string) by knownLowerHeaderName's switch.
        int hash = name.hashCode();
        int slot = (hash ^ (hash >>> 15)) & (LEARNED.length - 1);
        String first = LEARNED[slot];
        if (first != null && isLowerCaseOf(first, name)) {
            return first;
        }
        String second = LEARNED[slot ^ 1];
        if (second != null && isLowerCaseOf(second, name)) {
            return second;
        }
        String lower = toLowerCaseAscii(name, 0, name.length());
        if (lower.length() <= LEARNED_MAX_LENGTH) {
            LEARNED[first == null ? slot : slot ^ 1] = lower;
        }
        return lower;
    }

    /** Whether {@code lower} is exactly {@code toLowerCaseAscii(name)}. */
    private static boolean isLowerCaseOf(String lower, String name) {
        int length = name.length();
        if (lower.length() != length) {
            return false;
        }
        for (int i = 0; i < length; i++) {
            char c = name.charAt(i);
            if (lower.charAt(i) != (c >= 'A' && c <= 'Z' ? (char) (c + ('a' - 'A')) : c)) {
                return false;
            }
        }
        return true;
    }

    /**
     * The lower-case literal of a common HTTP/1.1 canonical header name
     * ({@code "Content-Type"} -> {@code "content-type"}), or {@code null} for
     * any other spelling. Shared by the servlet and the WebFlux header source.
     */
    static String knownLowerHeaderName(String name) {
        switch (name) {
            case "Host": return "host";
            case "Content-Type": return "content-type";
            case "Content-Length": return "content-length";
            case "Accept": return "accept";
            case "Accept-Encoding": return "accept-encoding";
            case "Accept-Language": return "accept-language";
            case "Authorization": return "authorization";
            case "Connection": return "connection";
            case "Cookie": return "cookie";
            case "User-Agent": return "user-agent";
            case "Referer": return "referer";
            case "Origin": return "origin";
            case "Cache-Control": return "cache-control";
            case "If-None-Match": return "if-none-match";
            case "If-Modified-Since": return "if-modified-since";
            case "X-Forwarded-For": return "x-forwarded-for";
            case "X-Forwarded-Host": return "x-forwarded-host";
            case "X-Forwarded-Proto": return "x-forwarded-proto";
            case "X-Request-Id": return "x-request-id";
            case "X-Forwarded-Port": return "x-forwarded-port";
            case "Sec-Fetch-Site": return "sec-fetch-site";
            case "Sec-Fetch-Mode": return "sec-fetch-mode";
            case "Sec-Fetch-Dest": return "sec-fetch-dest";
            case "Sec-Fetch-User": return "sec-fetch-user";
            case "Sec-Ch-Ua": return "sec-ch-ua";
            case "Sec-Ch-Ua-Mobile": return "sec-ch-ua-mobile";
            case "Sec-Ch-Ua-Platform": return "sec-ch-ua-platform";
            case "Upgrade-Insecure-Requests": return "upgrade-insecure-requests";
            case "Pragma": return "pragma";
            case "Priority": return "priority";
            case "Traceparent": return "traceparent";
            case "Tracestate": return "tracestate";
            case "If-Match": return "if-match";
            case "Range": return "range";
            // X-Vespera-App is the multi-app routing header sent on EVERY
            // request in multi-app deployments (the HeaderAppNameResolver
            // default); keep it on the allocation-free switch path instead of
            // falling through to a per-request char[]+String lowercase copy.
            case "X-Vespera-App": return "x-vespera-app";
            default: return null;
        }
    }

    /**
     * ASCII-lowercase {@code value[start, end)} into a fresh string. The single
     * ASCII fold used by both the {@code Connection}-token parser and the
     * header-name fallback: exactly one {@code char[]} and one {@code String}
     * are allocated on either path.
     */
    private static String toLowerCaseAscii(String value, int start, int end) {
        char[] chars = new char[end - start];
        for (int i = start; i < end; i++) {
            char c = value.charAt(i);
            chars[i - start] = (c >= 'A' && c <= 'Z') ? (char) (c + ('a' - 'A')) : c;
        }
        return new String(chars);
    }
}
