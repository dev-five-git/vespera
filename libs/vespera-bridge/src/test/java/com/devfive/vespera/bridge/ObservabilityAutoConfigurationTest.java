package com.devfive.vespera.bridge;

import static org.assertj.core.api.Assertions.assertThat;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.micrometer.core.instrument.MeterRegistry;
import io.micrometer.core.instrument.Timer;
import io.micrometer.core.instrument.simple.SimpleMeterRegistry;
import java.lang.reflect.Field;
import java.time.Duration;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * Autoconfiguration of the observability / lifecycle features: the
 * Micrometer observer, request-id wiring, {@code library-name} auto-init and
 * {@code shutdown-on-close}.
 */
@ExtendWith(NativeConfigReset.class)
class ObservabilityAutoConfigurationTest {

    private final WebApplicationContextRunner runner = new WebApplicationContextRunner()
            .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class,
                    VesperaBridgeAutoConfiguration.class,
                    VesperaBridgeMetricsAutoConfiguration.class));

    @Configuration(proxyBeanMethods = false)
    static class RegistryConfig {
        @Bean
        MeterRegistry meterRegistry() {
            return new SimpleMeterRegistry();
        }
    }

    @Test
    void micrometerObserverNeedsAMeterRegistryBean() {
        runner.run(ctx -> assertThat(ctx).doesNotHaveBean(MicrometerDispatchObserver.class));
        runner.withUserConfiguration(RegistryConfig.class)
                .run(ctx -> assertThat(ctx).hasSingleBean(MicrometerDispatchObserver.class));
    }

    @Test
    void controllerReportsToTheMicrometerTimerAndEchoesTheRequestId() {
        // The autoconfigured controller itself: its observers come from the
        // context (observers.orderedStream()), not a hand-built list.
        runner.withUserConfiguration(RegistryConfig.class)
                .withPropertyValues("vespera.bridge.exposed-apps=public").run(ctx -> {
            VesperaProxyController controller = ctx.getBean(VesperaProxyController.class);
            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/x");
            // An app outside exposed-apps is answered by the proxy itself (no native call).
            request.addHeader("X-Vespera-App", "nope");
            MockHttpServletResponse response = new MockHttpServletResponse();
            controller.proxy(request, response);

            assertEquals(404, response.getStatus());
            assertTrue(response.containsHeader("X-Request-Id"));
            Timer timer = ctx.getBean(MeterRegistry.class).get(MicrometerDispatchObserver.METER_NAME)
                    // The client-selected app is never a tag value verbatim.
                    .tags("app", "UNKNOWN", "mode", "NONE", "status", "404",
                            "outcome", "CLIENT_ERROR")
                    .timer();
            assertEquals(1, timer.count());
        });
    }

    @Test
    void requestIdPropertiesConfigureTheHeader() {
        runner.run(ctx -> assertEquals("X-Request-Id",
                ctx.getBean(VesperaBridgeProperties.class).getRequestId().effectiveHeader()));
        runner.withPropertyValues("vespera.bridge.request-id.header=X-Correlation-Id")
                .run(ctx -> assertEquals("X-Correlation-Id",
                        ctx.getBean(VesperaBridgeProperties.class).getRequestId().effectiveHeader()));
        runner.withPropertyValues("vespera.bridge.request-id.enabled=false")
                .run(ctx -> assertNull(
                        ctx.getBean(VesperaBridgeProperties.class).getRequestId().effectiveHeader()));
        VesperaBridgeProperties.RequestId blank = new VesperaBridgeProperties.RequestId();
        blank.setHeader(" ");
        assertNull(blank.effectiveHeader());
        blank.setHeader(null);
        assertNull(blank.effectiveHeader());
    }

    @Test
    void outcomeTagCoversEveryStatusClass() {
        assertEquals("PANIC", MicrometerDispatchObserver.outcome(500, true));
        assertEquals("SERVER_ERROR", MicrometerDispatchObserver.outcome(503, false));
        assertEquals("CLIENT_ERROR", MicrometerDispatchObserver.outcome(404, false));
        assertEquals("REDIRECTION", MicrometerDispatchObserver.outcome(302, false));
        assertEquals("SUCCESS", MicrometerDispatchObserver.outcome(200, false));
        assertEquals("INFORMATIONAL", MicrometerDispatchObserver.outcome(101, false));

        SimpleMeterRegistry registry = new SimpleMeterRegistry();
        new MicrometerDispatchObserver(registry).onComplete(new DispatchEvent(
                "admin", DispatchMode.DIRECT, "GET", "/p", 200, 1_000_000, false, "r"));
        assertEquals(1, registry.get("vespera.bridge.dispatch")
                .tags("app", "admin", "mode", "DIRECT", "status", "200", "outcome", "SUCCESS")
                .timer().count());
    }

    @Test
    void shutdownOnCloseIsOptInAndOnlyForAutoInitialisedLibraries() throws Exception {
        runner.run(ctx -> assertFalse(ctx.getBean(VesperaBridgeNativeSettings.class).autoInitialized()));
        runner.withPropertyValues("vespera.bridge.shutdown-on-close=true",
                        "vespera.bridge.shutdown-timeout=2s")
                .run(ctx -> {
                    assertEquals(Duration.ofSeconds(2),
                            ctx.getBean(VesperaBridgeProperties.class).getShutdownTimeout());
                    // No library-name here, so this context does not own the
                    // library: the block only checks the property binding and
                    // that the context is not an owner. The owner's stop path
                    // (last live context, timeout) is asserted below and in
                    // VesperaBridgeNativeLifecycleTest; this block never stops
                    // the runtime.
                    assertFalse(ctx.getBean(VesperaBridgeNativeSettings.class)
                            .autoInitialized());
                });
        VesperaBridgeProperties props = new VesperaBridgeProperties();
        props.setShutdownTimeout(null);
        assertEquals(Duration.ZERO, props.getShutdownTimeout());
        props.setLibraryName("demo");
        props.setShutdownOnClose(true);
        assertEquals("demo", props.getLibraryName());
        assertTrue(props.isShutdownOnClose());
        // The owner x shutdown-on-close wiring: only an auto-initialised library
        // with the property stops the runtime on close.
        assertTrue(VesperaBridgeNativeSettings.stopOnClose(true, true));
        assertFalse(VesperaBridgeNativeSettings.stopOnClose(true, false));
        assertFalse(VesperaBridgeNativeSettings.stopOnClose(false, true));
        assertFalse(VesperaBridgeNativeSettings.stopOnClose(false, false));
        // An owner holding its lease closes by stopping the runtime with its timeout.
        // A lease leaked by an earlier test would defer this synchronous stop (and leave
        // a pending 2 s stop armed for the next release), so require zero live leases.
        assertEquals(0, VesperaBridgeNativeLifecycle.liveLeases(),
                "another test left a live lease on the shared lifecycle");
        java.util.List<Duration> stops = new java.util.ArrayList<>();
        new VesperaBridgeNativeSettings(true, VesperaBridgeNativeLifecycle.acquire(), true,
                Duration.ofSeconds(2)).close(stops::add);
        assertEquals(java.util.List.of(Duration.ofSeconds(2)), stops);
    }

    @Test
    void autoInitSkipsBlankNamesAndAlreadyInitialisedLibraries() throws Exception {
        assertFalse(VesperaBridgeAutoConfiguration.autoInit(null));
        assertFalse(VesperaBridgeAutoConfiguration.autoInit("  "));
        Field loaded = VesperaBridge.class.getDeclaredField("loaded");
        loaded.setAccessible(true);
        Field nativeLoaded = VesperaBridge.class.getDeclaredField("nativeLoaded");
        nativeLoaded.setAccessible(true);
        Field loadedName = VesperaBridge.class.getDeclaredField("loadedLibraryName");
        loadedName.setAccessible(true);
        boolean previous = loaded.getBoolean(null);
        boolean previousNative = nativeLoaded.getBoolean(null);
        Object previousName = loadedName.get(null);
        try {
            loaded.setBoolean(null, true);
            nativeLoaded.setBoolean(null, true);
            loadedName.set(null, "demo");
            assertTrue(VesperaBridge.isInitialized());
            assertFalse(VesperaBridgeAutoConfiguration.autoInit("demo"),
                    "the same library the application loaded is a no-op");
            // A different library is refused exactly as VesperaBridge.init refuses it,
            // instead of being silently ignored (the app would dispatch to the wrong cdylib).
            IllegalStateException refused = org.junit.jupiter.api.Assertions.assertThrows(
                    IllegalStateException.class,
                    () -> VesperaBridgeAutoConfiguration.autoInit("other"));
            assertTrue(refused.getMessage().contains("'demo'"), refused.getMessage());
            assertTrue(refused.getMessage().contains("'other'"), refused.getMessage());
            // No cdylib in the unit suite: with the library marked loaded,
            // shutdown0 is unlinked and reported as false.
            nativeLoaded.setBoolean(null, true);
            assertFalse(VesperaBridge.shutdown(Duration.ofSeconds(-1)));
            assertFalse(VesperaBridge.isShutdown());
        } finally {
            nativeLoaded.setBoolean(null, previousNative);
            loaded.setBoolean(null, previous);
            loadedName.set(null, previousName);
        }
        assertFalse(VesperaBridge.shutdown(Duration.ofSeconds(1)), "not loaded: no-op");
    }
}
