package com.devfive.vespera.bridge;

import org.springframework.http.HttpHeaders;

import java.util.List;
import java.util.Map;

/**
 * The raw field lines of one request header, as {@code HttpHeaders.get(name)}
 * returns them (untokenized, unmodified), on Spring Framework 6.2 and 7.
 *
 * <p>The method exists in both lines but not with one descriptor: 6.2's
 * {@code HttpHeaders} implements {@code MultiValueMap} and inherits
 * {@code List<String> get(Object)} from {@code Map}; 7 declares
 * {@code List<String> get(String)} and drops the map supertype. The bridge
 * compiles against 7, so on 6.2 the lookup goes through the {@code Map}
 * interface instead — chosen once by a type check, no reflection (works in a
 * native image without metadata). {@code getValuesAsList(String)}, the one
 * common linkable alternative, tokenizes (quote stripping, whitespace
 * handling), so it is not a raw view.
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveHeaderLines {
    private ReactiveHeaderLines() {}

    /** Spring Framework 6.2: {@code HttpHeaders} is a {@code Map<String, List<String>>}. */
    private static final boolean HEADERS_ARE_A_MAP = Map.class.isAssignableFrom(HttpHeaders.class);

    /** The raw lines of {@code name} (case-insensitive lookup), or an empty list when absent. */
    static List<String> get(HttpHeaders headers, String name) {
        List<String> lines = HEADERS_ARE_A_MAP ? legacyGet(headers, name) : headers.get(name);
        return lines == null ? List.of() : lines;
    }

    /** Spring Framework 6.2's {@code get(Object)}, through the {@code Map} interface it implements there. */
    @SuppressWarnings("unchecked")
    private static List<String> legacyGet(HttpHeaders headers, String name) {
        return ((Map<String, List<String>>) (Object) headers).get(name);
    }
}
