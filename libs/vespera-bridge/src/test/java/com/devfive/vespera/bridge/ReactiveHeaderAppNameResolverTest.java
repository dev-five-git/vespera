package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import org.junit.jupiter.api.Test;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.slf4j.LoggerFactory;

class ReactiveHeaderAppNameResolverTest {

    @Test
    void unrestrictedWarningIsLoggedUnderTheReactiveResolverName() {
        Logger reactiveLog = (Logger) LoggerFactory.getLogger(ReactiveHeaderAppNameResolver.class);
        Logger servletLog = (Logger) LoggerFactory.getLogger(HeaderAppNameResolver.class);
        ListAppender<ILoggingEvent> reactive = new ListAppender<>();
        ListAppender<ILoggingEvent> servlet = new ListAppender<>();
        reactive.start();
        servlet.start();
        reactiveLog.addAppender(reactive);
        servletLog.addAppender(servlet);
        try {
            ReactiveHeaderAppNameResolver resolver = new ReactiveHeaderAppNameResolver("X-Vespera-App");
            MockServerWebExchange exchange = MockServerWebExchange.from(
                    MockServerHttpRequest.get("/x").header("X-Vespera-App", "admin"));
            assertEquals("admin", resolver.resolveAppName(exchange));
            assertEquals("admin", resolver.resolveAppName(exchange));

            assertEquals(1, reactive.list.size(), "one-time warning on the reactive logger");
            ILoggingEvent warning = reactive.list.get(0);
            assertEquals(ReactiveHeaderAppNameResolver.class.getName(), warning.getLoggerName());
            assertEquals(Level.WARN, warning.getLevel());
            assertTrue(warning.getFormattedMessage().contains("vespera.bridge.exposed-apps is not set"),
                    warning.getFormattedMessage());
            assertEquals(0, servlet.list.size(), "the servlet resolver's logger stays silent");
        } finally {
            reactiveLog.detachAppender(reactive);
            servletLog.detachAppender(servlet);
        }
    }

    @Test
    void allowlistEntryRustWouldRejectFailsStartupNamingTheEntry() {
        for (String bad : java.util.List.of("my app", "adm.in", "x".repeat(65), "admé")) {
            IllegalArgumentException failure = assertThrows(IllegalArgumentException.class,
                    () -> new ReactiveHeaderAppNameResolver("X-Vespera-App",
                            java.util.List.of("public", bad)), bad);
            assertTrue(failure.getMessage().contains("'" + bad + "'"), failure.getMessage());
        }
        ReactiveHeaderAppNameResolver trimmed = new ReactiveHeaderAppNameResolver(
                "X-Vespera-App", java.util.List.of(" public\t"));
        MockServerWebExchange exchange = MockServerWebExchange.from(
                MockServerHttpRequest.get("/x").header("X-Vespera-App", "public"));
        assertEquals("public", trimmed.resolveAppName(exchange));
    }
}
