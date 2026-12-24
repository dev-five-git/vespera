package com.devfive.vespera.bridge;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Full response-header decode ({@link WireHeaderReader#decode}) — status,
 * headers, metadata and {@code validation_errors} materialised into a
 * {@link WireHeaderReader.Decoded}. Split from {@link WireHeaderReader},
 * whose tokenizer it drives, to keep each file within the size cap.
 */
final class WireHeaderDecoder {
    private WireHeaderDecoder() {}

    /** An unflagged header end ({@code ,"metadata":{"version":"..."}}}) and the map it decodes to. */
    private record Ending(byte[] bytes, Map<String, String> metadata) {}

    /** Longest ending kept in {@link #lastEnding}. */
    private static final int ENDING_MAX = 64;
    /**
     * The ending decoded last. One native library puts the same version into
     * every response, so its map is built once. Racy by design: the record is
     * immutable, and any thread's is right for the bytes it holds.
     */
    private static Ending lastEnding;

    static WireHeaderReader.Decoded decodeRoot(WireHeaderReader r) {
        WireHeaderReader.Decoded out = new WireHeaderReader.Decoded();
        int seen = 0;
        int endingAt = -1;
        int status = r.openHeaders();
        if (status != 0) {
            out.status = status;
            seen = WireHeaderReader.SEEN_BY_OPEN_HEADERS;
            out.headers = readHeaders(r);
            Ending known = lastEnding;
            if (known != null && r.end - r.pos == known.bytes.length
                    && WireWords.holds(r.array, r.pos, known.bytes)) {
                out.metadata = known.metadata;
                return out;
            }
            if (r.end - r.pos <= ENDING_MAX && WireWords.closesUnflagged(r.array, r.pos, r.end)) {
                endingAt = r.pos;
            }
        } else {
            r.requireObjectStart();
            r.beginObject();
        }
        int key;
        while ((key = r.nextRootKey()) != WireHeaderReader.KEY_END) {
            seen = r.rejectDuplicateRootKey(seen, key);
            switch (key) {
                case WireHeaderReader.KEY_STATUS -> out.status = r.readStatusCode();
                case WireHeaderReader.KEY_HEADERS -> {
                    if (r.isObjectStart()) {
                        r.beginObject();
                        out.headers = readHeaders(r);
                    } else {
                        r.skipValue();
                    }
                }
                case WireHeaderReader.KEY_METADATA -> {
                    if (r.isObjectStart()) {
                        r.beginObject();
                        out.metadata = readStringMap(r);
                    } else {
                        r.skipValue();
                    }
                }
                case WireHeaderReader.KEY_VALIDATION -> {
                    if (r.isArrayStart()) {
                        r.beginArray();
                        out.validationErrors = new ArrayList<>(4);
                        while (r.hasNextElement()) {
                            if (!r.isObjectStart()) {
                                // Fixed schema is an array of objects; a
                                // non-object element (only on malformed
                                // input) is skipped so the cursor still
                                // reaches the array end cleanly.
                                r.skipValue();
                                continue;
                            }
                            r.beginObject();
                            Map<String, Object> entry = new WireMembers();
                            String k;
                            while ((k = r.nextKeyCanonical()) != null) {
                                entry = WireMembers.add(entry, k, r.readPrimitiveValue());
                            }
                            out.validationErrors.add(Collections.unmodifiableMap(entry));
                        }
                    } else {
                        r.skipValue();
                    }
                }
                // KEY_OTHER: "v" and any unknown field — value skipped,
                // never materialised.
                default -> r.skipValue();
            }
        }
        r.requireFullyConsumed();
        if (endingAt >= 0) {
            lastEnding = new Ending(Arrays.copyOfRange(r.array, endingAt, r.end), out.metadata);
        }
        return out;
    }

    /** The members of the entered {@code headers} object, {@code null} when it has none. */
    private static Map<String, Object> readHeaders(WireHeaderReader r) {
        Map<String, Object> headers = null;
        String k;
        while ((k = r.nextKeyCanonical()) != null) {
            Object value;
            if (r.isArrayStart()) {
                r.beginArray();
                List<String> list = new ArrayList<>(4);
                while (r.hasNextElement()) {
                    list.add(r.readString());
                }
                value = Collections.unmodifiableList(list);
            } else {
                value = r.readString();
            }
            headers = WireMembers.add(headers == null ? new WireMembers() : headers, k, value);
        }
        return headers;
    }

    /**
     * Read a string→string object (the {@code metadata} shape) into the
     * smallest map: {@link Map#of()} when empty, a single-entry immutable
     * {@link Map#of(Object, Object)} for the overwhelmingly common one-key
     * case ({@code {"version":...}}) — no hash table allocated — and a
     * mutable {@link LinkedHashMap} only for the rare 2+ key case (which
     * also tolerates duplicate keys, last-wins, like the prior map).
     * Assumes the object was already entered ({@link #beginObject}).
     */
    static Map<String, String> readStringMap(WireHeaderReader r) {
        String k0 = r.nextKeyCanonical();
        if (k0 == null) {
            return Map.of();
        }
        String v0 = r.readString();
        String k1 = r.nextKeyCanonical();
        if (k1 == null) {
            return Map.of(k0, v0);
        }
        Map<String, String> m = new LinkedHashMap<>(8);
        m.put(k0, v0);
        m.put(k1, r.readString());
        String k;
        while ((k = r.nextKeyCanonical()) != null) {
            m.put(k, r.readString());
        }
        return m;
    }
}
