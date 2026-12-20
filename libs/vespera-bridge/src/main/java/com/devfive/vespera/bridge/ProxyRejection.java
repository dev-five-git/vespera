package com.devfive.vespera.bridge;

import org.springframework.http.HttpStatusCode;
import org.springframework.web.server.ResponseStatusException;

/**
 * A client-triggerable proxy rejection ({@code 400}, {@code 404} for an app
 * outside {@code exposed-apps}, {@code 413}) answered by
 * {@link VesperaProxyController} as a plain-text {@link ProxyErrors} response.
 *
 * <p>Stackless: below {@code 500} the proxy never logs the exception, so
 * capturing the stack (80-150 frames under Spring Security) on every bogus
 * request would only cost CPU and allocation a client can trigger at will.
 * Status and reason are those of a plain {@link ResponseStatusException}.
 */
final class ProxyRejection extends ResponseStatusException {

    private static final long serialVersionUID = 1L;

    ProxyRejection(HttpStatusCode status, String reason) {
        super(status, reason);
    }

    @Override
    public synchronized Throwable fillInStackTrace() {
        return this;
    }
}
