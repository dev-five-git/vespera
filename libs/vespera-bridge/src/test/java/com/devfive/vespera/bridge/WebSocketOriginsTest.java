package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertDoesNotThrow;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;

/** Whose pages may open a WebSocket. */
class WebSocketOriginsTest {

    private static final WebSocketOrigins DEFAULT = new WebSocketOrigins(List.of());

    @ParameterizedTest
    @CsvSource(nullValues = "none", value = {
        // Not a browser.
        "none, app.example.com, 443",
        // The server's own pages. TLS may end before it: neither the scheme nor its port tells.
        "https://app.example.com, app.example.com, 443",
        "https://app.example.com, app.example.com, 80",
        "http://app.example.com, app.example.com, 80",
        "https://APP.example.com, app.EXAMPLE.com, -1",
        "http://localhost:8080, localhost, 8080",
        "http://[::1]:8080, [::1], 8080",
        "http://[::1], [::1], 80",
    })
    void thePagesOfTheServerMay(String origin, String host, int port) {
        assertDoesNotThrow(() -> DEFAULT.check(origin, host, port));
    }

    @ParameterizedTest
    @CsvSource({
        "https://evil.example.com, app.example.com, 443",
        "https://app.example.com.evil.com, app.example.com, 443",
        "https://app.example.com:8443, app.example.com, 443",
        "https://app.example.com, app.example.com, 8443",
        "http://localhost:3000, localhost, 8080",
        "http://app.example.com@evil.com, app.example.com, 80",
        "http://[::2]:8080, [::1], 8080",
        "null, app.example.com, 443",
        "'', app.example.com, 443",
        "app.example.com, app.example.com, 443",
        "https://, app.example.com, 443",
        "https://app.example.com:44x, app.example.com, 443",
    })
    void noOtherPageMay(String origin, String host, int port) {
        ProxyRejection refused =
                assertThrows(ProxyRejection.class, () -> DEFAULT.check(origin, host, port));
        assertEquals(403, refused.getStatusCode().value());
    }

    @Test
    void aListedPageMay() {
        WebSocketOrigins origins = new WebSocketOrigins(List.of("https://App.example.com/", "null"));
        assertDoesNotThrow(() -> origins.check("https://app.example.com", "api.example.com", 443));
        assertDoesNotThrow(() -> origins.check("null", "api.example.com", 443));
        assertDoesNotThrow(() -> origins.check("https://api.example.com", "api.example.com", 443));
        assertThrows(ProxyRejection.class, () -> origins.check("http://app.example.com", "api.example.com", 443));
        assertDoesNotThrow(() -> new WebSocketOrigins(List.of("*")).check("anything", "api.example.com", 443));
    }
}
