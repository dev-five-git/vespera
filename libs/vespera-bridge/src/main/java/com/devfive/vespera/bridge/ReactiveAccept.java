package com.devfive.vespera.bridge;

import org.springframework.http.HttpHeaders;

import java.util.List;
import java.util.Locale;

/**
 * {@code Accept} classification for the WebFlux proxy: exactly the answers of
 * {@link SmartDispatchModeResolver#acceptsStreaming} /
 * {@link SmartDispatchModeResolver#mayAcceptStreaming} over the value the
 * proxy used to build — {@code String.join(", ", headers.getValuesAsList(ACCEPT))}
 * — without building it for the common header.
 *
 * <p>{@code getValuesAsList} tokenizes every field line (Spring's
 * {@code tokenizeQuoted}: a leading {@code "} opens a quoted token whose quotes
 * and backslash escapes are removed, whitespace is dropped or trimmed
 * depending on the token's position, empty tokens are skipped) before the
 * classification splits the joined value again. For a <em>simple</em> line —
 * only printable ASCII ({@code 0x21-0x7E}) except {@code "} and {@code \},
 * plus single spaces directly after a {@code ,} or {@code ;} (what browsers
 * and HTTP clients send) — that tokenization changes nothing the
 * classification can see: the line's comma-separated pieces, trimmed, are
 * the tokens (a blank piece is skipped and never matches), and a space can
 * only lead a piece or a parameter, which the classification trims anyway.
 * Such lines are scanned in place, ASCII case ignored. Any other line takes
 * the old path ({@code getValuesAsList} + join) unchanged.
 *
 * <p>The quality value is decided like {@code zeroQuality}: the first
 * parameter starting with {@code q=} (after trimming) wins; a plain decimal
 * of at most {@value #FAST_Q_CHARS} characters ({@code 0}, {@code 0.8},
 * {@code 1.000}) is zero exactly when all its digits are (10 characters cannot
 * spell a non-zero decimal that rounds to {@code 0.0}); any other value falls
 * back to {@code Double.parseDouble} of the lower-cased, trimmed value — the
 * old computation — so odd forms ({@code 1e-400}, {@code -0}, {@code 0x0p0},
 * {@code -Infinity}) keep their old answers.
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveAccept {
    private ReactiveAccept() {}

    /** The request asked for a stream ({@code acceptsStreaming}). */
    static final int STREAMING = 1;
    /** A stream could match ({@code mayAcceptStreaming}). */
    static final int MAY_STREAM = 2;

    /** Longest {@code q} value decided without {@code Double.parseDouble}. */
    static final int FAST_Q_CHARS = 10;

    /** {@link #STREAMING} / {@link #MAY_STREAM} flags of the request's {@code Accept} lines. */
    static int classify(HttpHeaders headers) {
        List<String> lines = ReactiveHeaderLines.get(headers, "accept");
        int n = lines.size();
        if (n == 0) {
            return MAY_STREAM; // no Accept: mayAcceptStreaming(null)
        }
        for (int i = 0; i < n; i++) {
            String line = lines.get(i);
            if (line == null || !simple(line)) {
                return classifyJoined(headers);
            }
        }
        boolean streaming = false;
        boolean may = false;
        boolean anyRange = false;
        for (int i = 0; i < n; i++) {
            int found = scan(lines.get(i));
            streaming |= (found & STREAMING) != 0;
            may |= (found & MAY_STREAM) != 0;
            anyRange |= (found & ANY_RANGE) != 0;
        }
        // No non-blank range at all: the joined value was null (mayAcceptStreaming(null)).
        return (streaming ? STREAMING : 0) | (may || !anyRange ? MAY_STREAM : 0);
    }

    /**
     * {@link #classify(HttpHeaders)} of a request whose lines were already read:
     * {@code received} is {@code null} without an {@code Accept}, the
     * {@link String} of the only line (no second lookup), anything else for
     * several lines.
     */
    static int classify(Object received, HttpHeaders headers) {
        if (received == null) {
            return MAY_STREAM;
        }
        if (!(received instanceof String line)) {
            return classify(headers);
        }
        if (!simple(line)) {
            return classifyJoined(headers);
        }
        int found = scan(line);
        return (found & ANY_RANGE) == 0 ? MAY_STREAM : found & (STREAMING | MAY_STREAM);
    }

    /** The old computation, for a line {@link #simple} rejects. */
    static int classifyJoined(HttpHeaders headers) {
        List<String> tokens = headers.getValuesAsList(HttpHeaders.ACCEPT);
        String accept = tokens.isEmpty() ? null : String.join(", ", tokens);
        return (SmartDispatchModeResolver.acceptsStreaming(accept) ? STREAMING : 0)
                | (SmartDispatchModeResolver.mayAcceptStreaming(accept) ? MAY_STREAM : 0);
    }

    /**
     * Printable ASCII except {@code "} and {@code \}, plus single spaces right
     * after a {@code ,} or {@code ;}: lines {@code tokenizeQuoted} leaves as
     * their trimmed comma-separated pieces.
     */
    static boolean simple(String line) {
        char previous = 0;
        for (int i = 0, n = line.length(); i < n; i++) {
            char c = line.charAt(i);
            if (c == ' ') {
                if (previous != ',' && previous != ';') {
                    return false;
                }
            } else if (c < 0x21 || c > 0x7E || c == '"' || c == '\\') {
                return false;
            }
            previous = c;
        }
        return true;
    }

    private static final int ANY_RANGE = 4;

    /** Flags of one simple line: {@link #STREAMING}, {@link #MAY_STREAM}, {@link #ANY_RANGE}. */
    private static int scan(String line) {
        int len = line.length();
        int flags = 0;
        int start = 0;
        while (true) {
            int comma = line.indexOf(',', start);
            int end = comma < 0 ? len : comma;
            int ts = trimStart(line, start, end);
            if (ts < end) {
                flags |= ANY_RANGE;
                int semi = indexOf(line, ';', ts, end);
                int te = trimEnd(line, ts, semi < 0 ? end : semi);
                boolean streamType = isStreamingType(line, ts, te - ts);
                if ((streamType || isWildcardFor(line, ts, te - ts)) && !zeroQuality(line, semi, end)) {
                    flags |= MAY_STREAM;
                    if (streamType) {
                        return flags | STREAMING;
                    }
                }
            }
            if (comma < 0) {
                return flags;
            }
            start = comma + 1;
        }
    }

    /** {@code *}{@code /*}, {@code *}, {@code text/*} or {@code application/*}. */
    private static boolean isWildcardFor(String s, int from, int n) {
        return equalsLowerAscii(s, from, n, "*/*")
                || equalsLowerAscii(s, from, n, "*")
                || equalsLowerAscii(s, from, n, "text/*")
                || equalsLowerAscii(s, from, n, "application/*");
    }

    private static boolean isStreamingType(String s, int from, int n) {
        return equalsLowerAscii(s, from, n, "text/event-stream")
                || equalsLowerAscii(s, from, n, "application/x-ndjson")
                || equalsLowerAscii(s, from, n, "application/stream+json");
    }

    /** Whether {@code s[from, from+n)} equals the lower-case ASCII {@code token}, ASCII case ignored. */
    static boolean equalsLowerAscii(String s, int from, int n, String token) {
        if (n != token.length()) {
            return false;
        }
        for (int i = 0; i < n; i++) {
            char c = s.charAt(from + i);
            if (c >= 'A' && c <= 'Z') {
                c = (char) (c + ('a' - 'A'));
            }
            if (c != token.charAt(i)) {
                return false;
            }
        }
        return true;
    }

    /**
     * {@code zeroQuality(range.substring(semi))}: the first parameter of
     * {@code s(semi, end)} starting with {@code q=} (ASCII case ignored) after
     * trimming decides; none, or an unparsable value, is a non-zero quality.
     */
    private static boolean zeroQuality(String s, int semi, int end) {
        if (semi < 0) {
            return false;
        }
        int p = semi + 1;
        while (true) {
            int next = indexOf(s, ';', p, end);
            int paramEnd = next < 0 ? end : next;
            int ps = trimStart(s, p, paramEnd);
            int pe = trimEnd(s, ps, paramEnd);
            if (pe - ps >= 2 && (s.charAt(ps) == 'q' || s.charAt(ps) == 'Q') && s.charAt(ps + 1) == '=') {
                return zeroQualityValue(s, ps + 2, pe);
            }
            if (next < 0) {
                return false;
            }
            p = next + 1;
        }
    }

    /** {@code Double.parseDouble(lowerCasedValue.trim()) <= 0.0}; unparsable = {@code false}. */
    private static boolean zeroQualityValue(String s, int from, int to) {
        int vs = trimStart(s, from, to);
        int ve = trimEnd(s, vs, to);
        int n = ve - vs;
        if (n > 0 && n <= FAST_Q_CHARS) {
            boolean dot = false;
            boolean digit = false;
            boolean nonZero = false;
            boolean plain = true;
            for (int i = vs; i < ve && plain; i++) {
                char c = s.charAt(i);
                if (c >= '0' && c <= '9') {
                    digit = true;
                    nonZero |= c != '0';
                } else if (c == '.' && !dot) {
                    dot = true;
                } else {
                    plain = false;
                }
            }
            if (plain && digit) {
                return !nonZero;
            }
        }
        try {
            return Double.parseDouble(s.substring(from, to).toLowerCase(Locale.ROOT).trim()) <= 0.0;
        } catch (NumberFormatException unparsable) {
            return false;
        }
    }

    private static int indexOf(String s, char c, int from, int to) {
        for (int i = from; i < to; i++) {
            if (s.charAt(i) == c) {
                return i;
            }
        }
        return -1;
    }

    /** {@code String.trim()} bounds: characters {@code <= ' '} are trimmed. */
    private static int trimStart(String s, int from, int to) {
        while (from < to && s.charAt(from) <= ' ') {
            from++;
        }
        return from;
    }

    private static int trimEnd(String s, int from, int to) {
        while (to > from && s.charAt(to - 1) <= ' ') {
            to--;
        }
        return to;
    }
}
