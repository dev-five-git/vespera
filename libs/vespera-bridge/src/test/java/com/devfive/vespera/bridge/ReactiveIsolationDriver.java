package com.devfive.vespera.bridge;

import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import org.springframework.aot.hint.RuntimeHints;
import org.springframework.aot.hint.TypeReference;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.ReactiveWebApplicationContextRunner;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.annotation.ImportRuntimeHints;
import org.springframework.http.HttpHeaders;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.test.web.reactive.server.WebTestClient;
import org.springframework.web.reactive.config.EnableWebFlux;

/**
 * Runs inside the isolated class loader of {@link ReactiveNoServletClasspathTest}
 * (no servlet API, no Spring MVC) or {@link ReactiveOlderReactorTest}: exercises
 * the reactive proxy's buffered and streaming paths and its autoconfiguration.
 * Must not reference any servlet / Spring MVC type itself.
 */
public final class ReactiveIsolationDriver implements Callable<String> {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    /** Runs this class, as {@code isolated} loads it, on the current thread. */
    static void runIn(ClassLoader isolated) throws Exception {
        Thread thread = Thread.currentThread();
        ClassLoader previous = thread.getContextClassLoader();
        thread.setContextClassLoader(isolated);
        try {
            Callable<?> driver = (Callable<?>) Class.forName(ReactiveIsolationDriver.class.getName(), true, isolated)
                    .getDeclaredConstructor().newInstance();
            require("ok".equals(driver.call()), "the driver's answer");
        } finally {
            thread.setContextClassLoader(previous);
        }
    }

    @Override
    public String call() throws Exception {
        FakeTransport transport = new FakeTransport();
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App", List.of("admin")),
                new ExchangePrincipalResolver(), 1024, 1024, "X-Request-Id", List.of(event -> { }),
                CorsHandling.RUST);

        MockServerWebExchange buffered = MockServerWebExchange.from(MockServerHttpRequest.post("/x;jsessionid=1")
                .header("X-Vespera-App", "admin").header("Connection", "close").body("hi"));
        handler.handle(buffered).block(Duration.ofSeconds(5));
        require(buffered.getResponse().getStatusCode().value() == 200, "buffered status");
        require("ok".equals(buffered.getResponse().getBodyAsString().block()), "buffered body");
        require("hi".equals(transport.lastBody()), "request body");
        require("/x".equals(transport.lastHeader().get("path").asText()), "path parameters stripped");

        MockServerWebExchange streamed = MockServerWebExchange.from(MockServerHttpRequest.get("/events")
                .header(HttpHeaders.ACCEPT, "text/event-stream"));
        handler.handle(streamed).block(Duration.ofSeconds(5));
        require("data: a\n\ndata: b\n\n".equals(streamed.getResponse().getBodyAsString().block()),
                "streamed body");

        transport.pending = new CompletableFuture<>();
        MockServerWebExchange later = MockServerWebExchange.from(MockServerHttpRequest.post("/x").body("hi"));
        CompletableFuture<Void> answered = handler.handle(later).toFuture();
        transport.pending.complete(transport.response);
        answered.get(5, TimeUnit.SECONDS);
        require("ok".equals(later.getResponse().getBodyAsString().block()), "a body Rust answers later");

        AtomicReference<String> failure = new AtomicReference<>();
        new ReactiveWebApplicationContextRunner()
                .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class, VesperaBridgeReactiveAutoConfiguration.class))
                .withUserConfiguration(WebFluxConfig.class)
                .run(ctx -> {
                    if (ctx.getStartupFailure() != null) {
                        StringBuilder chain = new StringBuilder();
                        for (Throwable t = ctx.getStartupFailure(); t != null; t = t.getCause()) {
                            chain.append(" | caused by ").append(t);
                        }
                        failure.set(chain.toString());
                        return;
                    }
                    int status = ReactiveTestSupport.call(
                            WebTestClient.bindToApplicationContext(ctx).build().get().uri("/users")).status();
                    if (status != 503) {
                        failure.set("expected 503 without a native library, got " + status);
                    }
                });
        require(failure.get() == null, "autoconfiguration: " + failure.get());

        // The native-image hints the reactive autoconfiguration imports are servlet-free.
        ImportRuntimeHints imported = VesperaBridgeReactiveAutoConfiguration.class
                .getAnnotation(ImportRuntimeHints.class);
        require(imported != null && List.of(imported.value()).contains(VesperaSecurityRuntimeHints.class),
                "reactive runtime hints");
        // Spring Security is absent from this classpath, so the hints register
        // nothing for it; the call must complete without NoClassDefFoundError.
        RuntimeHints hints = new RuntimeHints();
        new VesperaSecurityRuntimeHints().registerHints(hints, getClass().getClassLoader());
        require(hints.reflection().getTypeHint(
                TypeReference.of(SecurityAuthorities.AUTHENTICATION)) == null,
                "security hints registered without Spring Security on the classpath");
        return "ok";
    }

    private static void require(boolean condition, String what) {
        if (!condition) {
            throw new AssertionError(what);
        }
    }
}
