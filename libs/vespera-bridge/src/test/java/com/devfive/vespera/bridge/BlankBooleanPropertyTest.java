package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.springframework.boot.test.context.runner.ApplicationContextRunner;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Conditional;
import org.springframework.context.annotation.Configuration;
import org.springframework.mock.env.MockEnvironment;

/**
 * A boolean property that is present but blank (for example
 * {@code management.health.vespera.enabled=${VESPERA_HEALTH_ENABLED:}} with the
 * variable unset) means unset: the default applies and nothing throws.
 */
class BlankBooleanPropertyTest {

    @Configuration(proxyBeanMethods = false)
    @Conditional(VesperaBridgeHealthAutoConfiguration.HealthIndicatorEnabled.class)
    static class HealthProbe {
        @Bean
        String healthProbeMarker() {
            return "enabled";
        }
    }

    private final ApplicationContextRunner runner = new ApplicationContextRunner();

    @Test
    void blankHealthEnabledFallsBackToDefaultTrue() {
        runner.withUserConfiguration(HealthProbe.class)
                .withPropertyValues(VesperaBridgeHealthAutoConfiguration.ENABLED_PROPERTY + "=")
                .run(ctx -> {
                    assertTrue(ctx.getStartupFailure() == null, String.valueOf(ctx.getStartupFailure()));
                    assertTrue(ctx.containsBean("healthProbeMarker"));
                });
    }

    @Test
    void blankHealthDefaultsFallsBackToDefaultTrue() {
        runner.withUserConfiguration(HealthProbe.class)
                .withPropertyValues(VesperaBridgeHealthAutoConfiguration.DEFAULTS_PROPERTY + "=")
                .run(ctx -> {
                    assertTrue(ctx.getStartupFailure() == null, String.valueOf(ctx.getStartupFailure()));
                    assertTrue(ctx.containsBean("healthProbeMarker"));
                });
    }

    @Test
    void blankHealthEnabledLetsDefaultsDisableTheIndicator() {
        runner.withUserConfiguration(HealthProbe.class)
                .withPropertyValues(VesperaBridgeHealthAutoConfiguration.ENABLED_PROPERTY + "=",
                        VesperaBridgeHealthAutoConfiguration.DEFAULTS_PROPERTY + "=false")
                .run(ctx -> assertFalse(ctx.containsBean("healthProbeMarker")));
    }

    @Test
    void blankHealthEnabledWithDefaultsTrueStaysEnabled() {
        runner.withUserConfiguration(HealthProbe.class)
                .withPropertyValues(VesperaBridgeHealthAutoConfiguration.ENABLED_PROPERTY + "=",
                        VesperaBridgeHealthAutoConfiguration.DEFAULTS_PROPERTY + "=true")
                .run(ctx -> assertTrue(ctx.containsBean("healthProbeMarker")));
    }

    @Test
    void explicitHealthFalseStillDisables() {
        runner.withUserConfiguration(HealthProbe.class)
                .withPropertyValues(VesperaBridgeHealthAutoConfiguration.ENABLED_PROPERTY + "=false")
                .run(ctx -> assertFalse(ctx.containsBean("healthProbeMarker")));
    }

    @Test
    void blankSpringdocUiEnabledKeepsTheDefaultExcludes() {
        MockEnvironment env = SpringdocUiPathsTest.with(Map.of("springdoc.swagger-ui.enabled", ""));
        assertEquals(List.of("/swagger-ui.html", "/swagger-ui/**"),
                SpringdocUiPaths.excludes(env, false));
    }
}
