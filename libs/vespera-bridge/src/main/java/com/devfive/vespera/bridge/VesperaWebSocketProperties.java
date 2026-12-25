package com.devfive.vespera.bridge;

import java.util.ArrayList;
import java.util.List;

/**
 * {@code vespera.bridge.websocket.*}: the WebSocket routes of the Rust app. The native library needs
 * the feature {@code ws} of {@code vespera}.
 */
public class VesperaWebSocketProperties {

    /**
     * Whether the proxy serves the WebSocket routes of the Rust app.  Default {@code true};
     * {@code false} passes a handshake on like any other request, and the app refuses it.
     */
    private boolean enabled = true;

    /**
     * Origins of the web pages that may open a WebSocket, as a browser sends them
     * ({@code https://app.example.com}), or {@code *} for all: a browser does not apply CORS to
     * WebSockets.  Default: only the pages of the server itself.  Any other is answered {@code 403},
     * a client that is not a browser never.
     */
    private List<String> allowedOrigins = new ArrayList<>();

    public boolean isEnabled() {
        return enabled;
    }

    public void setEnabled(boolean enabled) {
        this.enabled = enabled;
    }

    public List<String> getAllowedOrigins() {
        return allowedOrigins;
    }

    public void setAllowedOrigins(List<String> allowedOrigins) {
        this.allowedOrigins = allowedOrigins == null ? new ArrayList<>() : new ArrayList<>(allowedOrigins);
    }
}
