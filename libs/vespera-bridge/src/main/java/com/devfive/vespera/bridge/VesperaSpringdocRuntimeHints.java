package com.devfive.vespera.bridge;

import java.util.List;
import java.util.function.Predicate;
import org.springframework.aot.hint.ExecutableMode;
import org.springframework.aot.hint.RuntimeHints;
import org.springframework.aot.hint.RuntimeHintsRegistrar;
import org.springframework.aot.hint.TypeReference;
import org.springframework.util.ClassUtils;

/**
 * Spring AOT hints of the springdoc integration for a GraalVM native image.
 *
 * <p>{@link VesperaOpenApiDocsMapping} looks
 * {@code VesperaOpenApiDocsController#openApi(String)} up with
 * {@code getMethod} and registers it programmatically: the method carries no
 * {@code @RequestMapping}, so Spring's controller hint processing does not
 * cover it, and without this hint a native image fails at startup with
 * {@code NoSuchMethodException} (group mode, the default) — and could not
 * invoke the handler either.
 *
 * <p>Merge mode ({@link VesperaOpenApiMerger}) reaches swagger's mapper through
 * {@link SwaggerJson31}'s method handles: {@code Json31#mapper()}
 * ({@code Json#mapper()} for an OpenAPI 3.0 document) and the
 * {@code ObjectMapper#readValue(byte[], Class)} /
 * {@code ObjectMapper#writeValueAsString(Object)} of whichever Jackson line is
 * present (Jackson 2 for swagger-core 2.2.x, Jackson 3 for swagger-core 3).
 *
 * <p>Registered through {@code @ImportRuntimeHints} on
 * {@link VesperaSpringdocAutoConfiguration}.
 */
public final class VesperaSpringdocRuntimeHints implements RuntimeHintsRegistrar {

    @Override
    public void registerHints(RuntimeHints hints, ClassLoader classLoader) {
        hints.reflection().registerMethod(
                VesperaOpenApiDocsMapping.openApiMethod(), ExecutableMode.INVOKE);
        registerMergerHints(hints, type -> ClassUtils.isPresent(type, classLoader));
    }

    /** {@code present} answers whether an optional class is on the classpath. */
    static void registerMergerHints(RuntimeHints hints, Predicate<String> present) {
        for (String json : List.of(SwaggerJson31.JSON31, SwaggerJson31.JSON30)) {
            if (present.test(json)) {
                hints.reflection().registerType(TypeReference.of(json),
                        type -> type.withMethod("mapper", List.of(), ExecutableMode.INVOKE));
            }
        }
        for (String mapper : SwaggerJson31.MAPPER_TYPES) {
            if (present.test(mapper)) {
                hints.reflection().registerType(TypeReference.of(mapper), type -> type
                        .withMethod("readValue",
                                List.of(TypeReference.of(byte[].class), TypeReference.of(Class.class)),
                                ExecutableMode.INVOKE)
                        .withMethod("writeValueAsString", List.of(TypeReference.of(Object.class)),
                                ExecutableMode.INVOKE));
            }
        }
    }
}
