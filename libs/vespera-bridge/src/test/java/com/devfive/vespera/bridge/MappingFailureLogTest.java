package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpStatus;
import org.springframework.web.HttpMediaTypeNotSupportedException;
import org.springframework.web.HttpRequestMethodNotSupportedException;
import org.springframework.web.server.ResponseStatusException;

/**
 * Spring's own mapping rejections stay silent; any other failure of a mapping is
 * logged at WARN once per owner, and the owner's answer does not change.
 */
class MappingFailureLogTest {

    private final Logger logger = (Logger) LoggerFactory.getLogger(MappingFailureLog.class);
    private final ListAppender<ILoggingEvent> appender = new ListAppender<>();

    @BeforeEach
    void attach() {
        appender.start();
        logger.addAppender(appender);
    }

    @AfterEach
    void detach() {
        logger.detachAppender(appender);
    }

    @Test
    void springRejectionsAreRecognised() {
        assertTrue(MappingFailureLog.isSpringRejection(
                new HttpRequestMethodNotSupportedException("POST")));
        assertTrue(MappingFailureLog.isSpringRejection(
                new HttpMediaTypeNotSupportedException("text/plain")));
        assertTrue(MappingFailureLog.isSpringRejection(
                new ResponseStatusException(HttpStatus.NOT_ACCEPTABLE, "no")));
        assertFalse(MappingFailureLog.isSpringRejection(new IllegalStateException("bug")));
    }

    @Test
    void aSpringRejectionIsSilent() {
        new MappingFailureLog("owner").record(new Object(),
                new HttpRequestMethodNotSupportedException("POST"));
        assertEquals(List.of(), appender.list);
    }

    @Test
    void anUnexpectedFailureIsLoggedOnceAtWarn() {
        MappingFailureLog failures = new MappingFailureLog("owner");
        failures.record(new Object(), new IllegalStateException("bug one"));
        failures.record(new Object(), new IllegalStateException("bug two"));

        assertEquals(1, appender.list.size());
        ILoggingEvent event = appender.list.get(0);
        assertEquals(Level.WARN, event.getLevel());
        assertTrue(event.getFormattedMessage().startsWith("owner: handler mapping "),
                event.getFormattedMessage());
        assertTrue(event.getFormattedMessage().contains("IllegalStateException"),
                event.getFormattedMessage());
    }

    @Test
    void eachOwnerLogsItsOwnFirstFailure() {
        new MappingFailureLog("first").record(new Object(), new IllegalStateException("a"));
        new MappingFailureLog("second").record(new Object(), new IllegalStateException("b"));

        assertEquals(2, appender.list.size());
    }
}
