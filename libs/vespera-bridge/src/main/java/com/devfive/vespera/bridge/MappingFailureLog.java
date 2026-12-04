package com.devfive.vespera.bridge;

import java.util.concurrent.atomic.AtomicBoolean;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.web.HttpMediaTypeException;
import org.springframework.web.HttpRequestMethodNotSupportedException;
import org.springframework.web.server.ResponseStatusException;

/**
 * Separates the rejections Spring raises on purpose (405, 406, 415 and the
 * {@link ResponseStatusException} family) from a genuine failure inside another
 * handler mapping. The rejections are expected and stay silent; any other
 * failure is treated as the caller already treats it and logged once per owner,
 * so an unrelated bug does not silently move requests between Rust and Java.
 */
final class MappingFailureLog {

    private static final Logger log = LoggerFactory.getLogger(MappingFailureLog.class);

    private final String owner;
    private final AtomicBoolean warned = new AtomicBoolean();

    /** {@code owner} names the component in the WARN line (e.g. its class name). */
    MappingFailureLog(String owner) {
        this.owner = owner;
    }

    /** Whether {@code failure} is one of Spring's own mapping rejections. */
    static boolean isSpringRejection(Throwable failure) {
        return failure instanceof HttpRequestMethodNotSupportedException
                || failure instanceof HttpMediaTypeException
                || failure instanceof ResponseStatusException;
    }

    /** Logs a non-rejection failure of {@code mapping} once per owner; a rejection is silent. */
    void record(Object mapping, Throwable failure) {
        if (isSpringRejection(failure) || !warned.compareAndSet(false, true)) {
            return;
        }
        log.warn("{}: handler mapping {} failed while matching a request ({}); the request is "
                + "not treated as proxied or as a match. Further failures are not logged.",
                owner, mapping.getClass().getName(), failure.toString(), failure);
    }
}
