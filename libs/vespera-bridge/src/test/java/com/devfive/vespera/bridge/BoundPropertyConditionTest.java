package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.context.properties.bind.BindException;
import org.springframework.boot.test.context.assertj.AssertableWebApplicationContext;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;
import org.springframework.core.env.MapPropertySource;

/**
 * A bean that depends on a {@code vespera.bridge.*} property is there exactly
 * when the value {@link VesperaBridgeProperties} was bound to says so, however
 * it is written: {@code 1} from a container's environment, {@code yes},
 * {@code true} with the space an editor left behind it, or nothing at all.
 */
@ExtendWith(NativeConfigReset.class)
class BoundPropertyConditionTest {

    private static final String PREFIX = "vespera.bridge.";

    private final WebApplicationContextRunner runner = new WebApplicationContextRunner()
            .withConfiguration(AutoConfigurations.of(VesperaBridgeCoreAutoConfiguration.class,
                    VesperaBridgeAutoConfiguration.class, VesperaSpringdocAutoConfiguration.class));

    /** Run with {@code value} exactly as given ({@code withPropertyValues} would trim it). */
    private void with(String value, String[] names, Consumer<AssertableWebApplicationContext> check) {
        Map<String, Object> source = new HashMap<>();
        for (String name : names) {
            source.put(PREFIX + name, value);
        }
        runner.withInitializer(ctx -> ctx.getEnvironment().getPropertySources()
                .addFirst(new MapPropertySource("under test", source))).run(check::accept);
    }

    private static boolean has(AssertableWebApplicationContext ctx, Class<?> bean) {
        return ctx.getBeanNamesForType(bean).length > 0;
    }

    private static VesperaBridgeProperties started(AssertableWebApplicationContext ctx) {
        assertEquals(null, ctx.getStartupFailure());
        return ctx.getBean(VesperaBridgeProperties.class);
    }

    @ParameterizedTest
    @ValueSource(strings = {"true", "TRUE", "yes", "on", "1", "true ", "\tOn", "false", "no", "off", "0", "False "})
    void aSwitchIsOnWhenItIsBoundToTrue(String value) {
        with(value, new String[] {"controller-enabled"}, ctx -> assertEquals(
                started(ctx).isControllerEnabled(), has(ctx, VesperaProxyController.class), "controller-enabled"));
        with(value, new String[] {"fast-handler-adapter", "multipart-passthrough",
                "clear-threadlocals-after-request", "springdoc.enabled"}, ctx -> {
            VesperaBridgeProperties props = started(ctx);
            assertEquals(props.isFastHandlerAdapter(), has(ctx, VesperaProxyHandlerAdapter.class),
                    "fast-handler-adapter");
            assertEquals(props.isMultipartPassthrough(), has(ctx, VesperaProxyMultipartResolver.Installer.class),
                    "multipart-passthrough");
            assertEquals(props.isClearThreadlocalsAfterRequest(),
                    ctx.containsBean("vesperaBridgeThreadLocalCleanupFilter"), "clear-threadlocals-after-request");
            assertEquals(props.getSpringdoc().isEnabled(), has(ctx, VesperaOpenApiSource.class),
                    "springdoc.enabled");
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"rust", "Rust ", "", "  ", "spring", " SPRING"})
    void preflightsGoWhereCorsIsBoundTo(String value) {
        with(value, new String[] {"cors"}, ctx -> assertEquals(
                started(ctx).getCors() == CorsHandling.RUST, has(ctx, VesperaPreflightHandlerMapping.class)));
    }

    @ParameterizedTest
    @ValueSource(strings = {"group", "Group ", "", "  ", "merge", " MERGE"})
    void theDocumentsAreShownTheWayTheModeIsBoundTo(String value) {
        with(value, new String[] {"springdoc.mode"}, ctx -> {
            boolean merge = started(ctx).getSpringdoc().getMode() == VesperaSpringdocProperties.Mode.MERGE;
            assertEquals(merge, has(ctx, VesperaOpenApiMerger.class));
            assertEquals(!merge, has(ctx, VesperaOpenApiDocsController.class));
            assertEquals(!merge, has(ctx, VesperaOpenApiDocsMapping.class));
            assertEquals(!merge, ctx.containsBean("vesperaSwaggerUiUrls"));
        });
    }

    /** What Boot's failure analysis needs to name the property, its value and the valid ones. */
    @Test
    void aValueThatDoesNotBindFailsTheStartAsABindingFailure() {
        for (String name : new String[] {"controller-enabled", "cors", "springdoc.mode"}) {
            with("maybe", new String[] {name}, ctx -> {
                Throwable cause = ctx.getStartupFailure();
                assertNotNull(cause, name);
                while (!(cause instanceof BindException)) {
                    cause = cause.getCause();
                    assertNotNull(cause, name + ": no BindException in " + ctx.getStartupFailure());
                }
                assertTrue(cause.getMessage().contains(PREFIX + name), cause.getMessage());
            });
        }
    }
}
