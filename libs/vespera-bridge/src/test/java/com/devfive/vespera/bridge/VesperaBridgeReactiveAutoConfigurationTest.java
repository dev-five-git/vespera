package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.ReactiveWebApplicationContextRunner;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;
import org.springframework.context.annotation.Configuration;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.test.web.reactive.server.WebTestClient;
import org.springframework.web.reactive.config.EnableWebFlux;
import reactor.core.publisher.Mono;

/**
 * {@link VesperaBridgeReactiveAutoConfiguration}: active only in a REACTIVE
 * web application (the servlet configuration only in a SERVLET one), every
 * bean replaceable, and the autoconfigured proxy reachable end to end.
 */
@ExtendWith(NativeConfigReset.class)
class VesperaBridgeReactiveAutoConfigurationTest {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    private final ReactiveWebApplicationContextRunner reactive = new ReactiveWebApplicationContextRunner()
            .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class,
                    VesperaBridgeAutoConfiguration.class, VesperaBridgeReactiveAutoConfiguration.class));

    @Test
    void startupWarningNamesTheProxyOnlyWhenOneExists() {
        org.junit.jupiter.api.Assumptions.assumeFalse(VesperaBridge.isInitialized(),
                "the warning is only logged while the library is not loaded");
        ch.qos.logback.classic.Logger logger = (ch.qos.logback.classic.Logger)
                org.slf4j.LoggerFactory.getLogger(VesperaBridgeReactiveAutoConfiguration.class);
        ch.qos.logback.core.read.ListAppender<ch.qos.logback.classic.spi.ILoggingEvent> warnings =
                new ch.qos.logback.core.read.ListAppender<>();
        warnings.start();
        logger.addAppender(warnings);
        try {
            reactive.withPropertyValues("vespera.bridge.controller-enabled=false").run(ctx -> ctx
                    .getBean("vesperaBridgeStartupCheck", org.springframework.boot.CommandLineRunner.class).run());
            reactive.run(ctx -> ctx
                    .getBean("vesperaBridgeStartupCheck", org.springframework.boot.CommandLineRunner.class).run());
            assertEquals(2, warnings.list.size());
            assertEquals(VesperaBridgeCoreAutoConfiguration.startupWarning(false),
                    warnings.list.get(0).getFormattedMessage());
            assertFalse(warnings.list.get(0).getFormattedMessage().contains("proxy"));
            assertEquals(VesperaBridgeCoreAutoConfiguration.startupWarning(true),
                    warnings.list.get(1).getFormattedMessage());
        } finally {
            logger.detachAppender(warnings);
        }
    }

    @Test
    void reactiveApplicationGetsTheReactiveProxyOnly() {
        reactive.run(ctx -> {
            assertTrue(ctx.containsBean("vesperaReactiveProxyHandler"));
            assertEquals(1, ctx.getBeansOfType(VesperaReactiveHandlerMapping.class).size());
            assertEquals(1, ctx.getBeansOfType(VesperaReactivePreflightFilter.class).size());
            assertInstanceOf(ReactiveHeaderAppNameResolver.class, ctx.getBean(ReactiveAppNameResolver.class));
            assertInstanceOf(ExchangePrincipalResolver.class, ctx.getBean(ReactivePrincipalResolver.class));
            assertEquals(1, ctx.getBeansOfType(VesperaClient.class).size());
            assertEquals(1, ctx.getBeansOfType(VesperaBridgeNativeSettings.class).size());
            assertTrue(ctx.getBeansOfType(VesperaProxyController.class).isEmpty());
            assertTrue(ctx.getBeansOfType(AppNameResolver.class).isEmpty());
        });
    }

    @Test
    void servletApplicationGetsTheServletProxyOnly() {
        new WebApplicationContextRunner()
                .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class,
                        VesperaBridgeAutoConfiguration.class, VesperaBridgeReactiveAutoConfiguration.class))
                .run(ctx -> {
                    assertEquals(1, ctx.getBeansOfType(VesperaProxyController.class).size());
                    assertTrue(ctx.getBeansOfType(VesperaReactiveProxyHandler.class).isEmpty());
                    assertTrue(ctx.getBeansOfType(ReactiveAppNameResolver.class).isEmpty());
                });
    }

    @Test
    void propertiesShapeTheReactiveBeans() {
        reactive.withPropertyValues(
                        "vespera.bridge.exposed-apps=public",
                        "vespera.bridge.forward-principal=false",
                        "vespera.bridge.cors=spring")
                .run(ctx -> {
                    ReactiveHeaderAppNameResolver apps =
                            (ReactiveHeaderAppNameResolver) ctx.getBean(ReactiveAppNameResolver.class);
                    assertTrue(apps.isRestricted());
                    MockServerWebExchange exchange = MockServerWebExchange.from(
                            MockServerHttpRequest.get("/x").header("X-Vespera-App", "admin"));
                    assertThrows(UnknownAppException.class, () -> apps.resolveAppName(exchange));
                    ReactivePrincipalResolver principals = ctx.getBean(ReactivePrincipalResolver.class);
                    assertFalse(principals instanceof ExchangePrincipalResolver);
                    assertTrue(ctx.getBeansOfType(VesperaReactivePreflightFilter.class).isEmpty());
                    assertEquals(1, ctx.getBeansOfType(VesperaReactiveHandlerMapping.class).size());
                });
        reactive.withPropertyValues("vespera.bridge.controller-enabled=false").run(ctx -> {
            assertTrue(ctx.getBeansOfType(VesperaReactiveProxyHandler.class).isEmpty());
            assertTrue(ctx.getBeansOfType(VesperaReactiveHandlerMapping.class).isEmpty());
            assertTrue(ctx.getBeansOfType(VesperaReactivePreflightFilter.class).isEmpty());
            assertEquals(1, ctx.getBeansOfType(VesperaClient.class).size());
        });
        reactive.withPropertyValues("vespera.bridge.include-patterns=/{bad").run(ctx ->
                assertTrue(causedByInvalidIncludePattern(ctx.getStartupFailure()),
                        "invalid pattern fails startup, naming the property and the bad entry"));
    }

    @Test
    void theEventLoopPollsHandlersOnlyWhenAskedTo() {
        reactive.run(ctx -> assertFalse(ctx.getBean(VesperaReactiveProxyHandler.class).pollFirst));
        reactive.withPropertyValues("vespera.bridge.reactive-poll-first=true").run(ctx ->
                assertTrue(ctx.getBean(VesperaReactiveProxyHandler.class).pollFirst));
        assertFalse(new VesperaReactiveProxyHandler(exchange -> null).pollFirst);
    }

    private static boolean causedByInvalidIncludePattern(Throwable failure) {
        for (Throwable cause = failure; cause != null; cause = cause.getCause()) {
            if (cause instanceof IllegalArgumentException
                    && String.valueOf(cause.getMessage()).contains("include-patterns")
                    && String.valueOf(cause.getMessage()).contains("'/{bad'")) {
                return true;
            }
        }
        return false;
    }

    @Test
    void streamingExecutorIsBoundedConfigurableAndClosedWithTheContext() {
        VesperaStreamingExecutor[] seen = new VesperaStreamingExecutor[1];
        reactive.withPropertyValues(
                        "vespera.bridge.reactive-streaming.max-threads=3",
                        "vespera.bridge.reactive-streaming.max-queued=7")
                .run(ctx -> {
                    VesperaStreamingExecutor executor = ctx.getBean(VesperaStreamingExecutor.class);
                    assertEquals(3, executor.maxThreads());
                    assertEquals(7, executor.maxQueued());
                    assertFalse(executor.isClosed());
                    seen[0] = executor;
                });
        assertTrue(seen[0].isClosed(), "closed on context close");
        reactive.run(ctx -> {
            VesperaStreamingExecutor executor = ctx.getBean(VesperaStreamingExecutor.class);
            assertEquals(VesperaStreamingExecutor.defaultMaxThreads(), executor.maxThreads());
            assertEquals(VesperaStreamingExecutor.DEFAULT_MAX_QUEUED, executor.maxQueued());
        });
        reactive.withPropertyValues("vespera.bridge.controller-enabled=false").run(ctx ->
                assertTrue(ctx.getBeansOfType(VesperaStreamingExecutor.class).isEmpty()));
        VesperaStreamingExecutor mine = new VesperaStreamingExecutor(1, 0);
        reactive.withBean(VesperaStreamingExecutor.class, () -> mine).run(ctx ->
                assertSame(mine, ctx.getBean(VesperaStreamingExecutor.class)));
    }

    @Test
    void userBeansWin() {
        ReactiveAppNameResolver apps = exchange -> "custom";
        ReactivePrincipalResolver principals = exchange -> Mono.just(VesperaPrincipal.of("svc"));
        VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(apps);
        reactive.withBean(ReactiveAppNameResolver.class, () -> apps)
                .withBean(ReactivePrincipalResolver.class, () -> principals)
                .run(ctx -> {
                    assertSame(apps, ctx.getBean(ReactiveAppNameResolver.class));
                    assertSame(principals, ctx.getBean(ReactivePrincipalResolver.class));
                });
        reactive.withBean("myHandler", VesperaReactiveProxyHandler.class, () -> handler)
                .run(ctx -> {
                    assertSame(handler, ctx.getBean(VesperaReactiveProxyHandler.class));
                    assertEquals(1, ctx.getBeansOfType(VesperaReactiveHandlerMapping.class).size());
                });
    }

    @Test
    void autoconfiguredProxyServesTheUrlSpaceEndToEnd() {
        org.junit.jupiter.api.Assumptions.assumeFalse(VesperaBridge.isInitialized(),
                "the 503 answer is only given while the native library is not loaded");
        reactive.withUserConfiguration(WebFluxConfig.class)
                .withPropertyValues("vespera.bridge.exclude-patterns=/static/**")
                .run(ctx -> {
                    WebTestClient client = WebTestClient.bindToApplicationContext(ctx).build();
                    // No native library in the unit suite: the proxy answers 503 ...
                    ReactiveTestSupport.Result unavailable = ReactiveTestSupport.call(client.get().uri("/users/1"));
                    assertEquals(503, unavailable.status());
                    assertTrue(unavailable.header("X-Request-Id") != null);
                    assertEquals(ProxyErrors.NOT_INITIALIZED, unavailable.body());
                    // ... while excluded paths fall through to WebFlux (404).
                    assertEquals(404, ReactiveTestSupport.call(client.get().uri("/static/app.js")).status());
                });
    }

    @Test
    void metricsObserverIsWiredIntoTheReactiveProxy() {
        org.junit.jupiter.api.Assumptions.assumeFalse(VesperaBridge.isInitialized(),
                "the 503 answer is only given while the native library is not loaded");
        List<DispatchEvent> events = new java.util.concurrent.CopyOnWriteArrayList<>();
        reactive.withUserConfiguration(WebFluxConfig.class)
                .withBean(DispatchObserver.class, () -> events::add)
                .run(ctx -> {
                    assertEquals(503, ReactiveTestSupport.call(
                            WebTestClient.bindToApplicationContext(ctx).build().get().uri("/users")).status());
                    // The observer runs after the response hand-off (VesperaReactiveProxyHandler.fail),
                    // so the client can be done before the event is recorded: wait, bounded.
                    long deadline = System.nanoTime() + 5_000_000_000L;
                    while (events.isEmpty() && System.nanoTime() < deadline) {
                        Thread.sleep(5);
                    }
                    assertEquals(1, events.size());
                    assertEquals(503, events.get(0).status());
                });
    }
}
