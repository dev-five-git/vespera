package com.devfive.vespera.bridge;

import java.net.URI;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.stream.Collectors;
import org.springframework.http.HttpStatus;

/**
 * The web pages that may open a WebSocket ({@code vespera.bridge.websocket.allowed-origins}).
 *
 * <p>A browser lets every page open one to any server and sends the cookies along: what CORS decides
 * for other requests is left to the server. As in Spring's own WebSocket support, only the pages of
 * the server itself may unless others are named. A request without an {@code Origin} is not from a
 * page.
 *
 * <p>Package-private: an internal collaborator of both proxies.
 */
final class WebSocketOrigins {

    /** Body of the {@code 403}. */
    static final String REFUSED =
            "WebSocket origin not allowed (vespera.bridge.websocket.allowed-origins)";

    /** In lower case, {@code null} for all. */
    private final Set<String> allowed;

    /** @param allowed origins as a browser sends them, or {@code *} for all */
    WebSocketOrigins(List<String> allowed) {
        this.allowed = allowed.contains("*") ? null : allowed.stream()
                .map(origin -> origin.toLowerCase(Locale.ROOT).replaceFirst("/$", ""))
                .collect(Collectors.toSet());
    }

    /**
     * Refuses a page that may not.
     *
     * @param origin the {@code Origin} of the request, or {@code null}
     * @param host   the host the request asked for
     * @param port   its port, or {@code -1}
     */
    void check(String origin, String host, int port) {
        if (origin != null && allowed != null && !allowed.contains(origin.toLowerCase(Locale.ROOT))
                && !isOf(origin, host, port)) {
            throw new ProxyRejection(HttpStatus.FORBIDDEN, REFUSED);
        }
    }

    /**
     * Whether {@code origin} is {@code host:port}. The scheme is not compared: behind a proxy that ends
     * TLS a page of {@code https} opens a WebSocket of {@code http}.
     */
    private static boolean isOf(String origin, String host, int port) {
        try {
            URI page = URI.create(origin);
            boolean samePort = page.getPort() == port
                    || page.getPort() < 0 && (port == 80 || port == 443);
            return samePort && page.getHost() != null && page.getHost().equalsIgnoreCase(host);
        } catch (IllegalArgumentException unreadable) {
            return false;
        }
    }
}
