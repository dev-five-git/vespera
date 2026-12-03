package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;

/**
 * A repeated request header must reach Rust with the same bytes whichever
 * container served it: the servlet twin joins every value after the first with
 * the separator, empty values included, and so must the WebFlux join.
 */
class ReactiveHeaderJoinParityTest {

    @Test
    void emptyLeadingValueKeepsTheSeparator() {
        assertParity("x-a", ", x", List.of("", "x"));
        assertParity("x-a", "x, ", List.of("x", ""));
        assertParity("x-a", ", ", List.of("", ""));
    }

    @Test
    void emptyLeadingCookieKeepsTheSemicolonSeparator() {
        assertParity("cookie", "; a=1", List.of("", "a=1"));
        assertParity("cookie", "a=1; ", List.of("a=1", ""));
    }

    /** Joins the same repeated values through both containers and compares. */
    private static void assertParity(String name, String expected, List<String> values) {
        MockHttpServletRequest servlet = new MockHttpServletRequest();
        for (String value : values) {
            servlet.addHeader(name, value);
        }
        Map<String, String> servletHeaders = HeaderPolicy.collectHeaders(servlet);
        assertEquals(expected, servletHeaders.get(name), "servlet join of " + values);
        assertEquals(servletHeaders.get(name),
                ReactiveHeaderSource.join(name, values), "reactive join of " + values);
    }
}
