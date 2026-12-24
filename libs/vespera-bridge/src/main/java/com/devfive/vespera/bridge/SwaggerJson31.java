package com.devfive.vespera.bridge;

import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.reflect.Method;
import java.util.List;

/**
 * swagger-core's {@code io.swagger.v3.core.util.Json31} mapper, reached without
 * linking against a Jackson major version.
 *
 * <p>{@code Json31.mapper()} returns {@code com.fasterxml.jackson.databind.ObjectMapper}
 * (Jackson 2) in swagger-core 2.2.x (springdoc 2.x, 3.0-3.2.0) and
 * {@code tools.jackson.databind.ObjectMapper} (Jackson 3) in swagger-core 3
 * (springdoc 3.2.1+). A direct call compiled against one fails with
 * {@code NoSuchMethodError} on the other, so the three method handles
 * ({@code Json31.mapper()}, {@code ObjectMapper#readValue(byte[], Class)},
 * {@code ObjectMapper#writeValueAsString(Object)}, present with these signatures
 * in both lines) are resolved from the type the no-argument {@code mapper()}
 * declares, once, on the first {@link #read} or {@link #write} (not when this
 * class loads).
 *
 * <p>{@code Json31.mapper()} itself is called per use. In swagger-core 2.2.x
 * that is always the one mapper {@code Json31} builds (it has no setter); in
 * swagger-core 3 an application can replace it ({@code Json31.mapper(ObjectMapper)},
 * {@code configure}, {@code addModule}, {@code reset}), and the replacement
 * is the mapper used from then on.
 *
 * <p>Failures: when the handles cannot be resolved (no usable {@code Json31}),
 * every call throws an {@link IllegalStateException} naming the cause.
 * A checked exception of the mapper (Jackson 2's {@code IOException} family)
 * is wrapped in an {@link IllegalArgumentException}; unchecked ones (every
 * Jackson 3 failure) and errors propagate as thrown. The merger logs either
 * and skips that app's document.
 *
 * <p>{@link #read} takes UTF-8 bytes (the merged document, or the fetched one
 * when the merge changed nothing); {@link #write} returns a {@code String}
 * (springdoc's own component, to compare a clashing one with).
 *
 * <p>With {@code openApi30} the mapper is that of {@code io.swagger.v3.core.util.Json}, for
 * a springdoc document of OpenAPI 3.0: swagger keeps the {@code type} of a 3.0 and of a 3.1
 * schema in different fields, and writes only that of the document's version.
 *
 * <p>GraalVM: {@link VesperaSpringdocRuntimeHints} registers the three
 * methods for reflection, for each Jackson line on the classpath.
 */
final class SwaggerJson31 {

    static final String JSON31 = "io.swagger.v3.core.util.Json31";
    static final String JSON30 = "io.swagger.v3.core.util.Json";
    /** The {@code ObjectMapper} types {@code Json31.mapper()} returns: Jackson 2, Jackson 3. */
    static final List<String> MAPPER_TYPES =
            List.of("com.fasterxml.jackson.databind.ObjectMapper", "tools.jackson.databind.ObjectMapper");

    private SwaggerJson31() {
    }

    /** {@code Json31.mapper().readValue(utf8Json, type)}: UTF-8 bytes, Jackson's fastest input (no String). */
    static <T> T read(byte[] utf8Json, Class<T> type) {
        return read(false, utf8Json, type);
    }

    static <T> T read(boolean openApi30, byte[] utf8Json, Class<T> type) {
        Handles handles = Handles.get(openApi30);
        try {
            Object mapper = (Object) handles.mapper.invokeExact();
            return type.cast((Object) handles.read.invokeExact(mapper, utf8Json, (Class<?>) type));
        } catch (RuntimeException | Error failure) {
            throw failure;
        } catch (Throwable failure) { // Jackson 2's checked JsonProcessingException
            throw new IllegalArgumentException(failure.getMessage(), failure);
        }
    }

    /** {@code Json31.mapper().writeValueAsString(value)}. */
    static String write(Object value) {
        return write(false, value);
    }

    static String write(boolean openApi30, Object value) {
        Handles handles = Handles.get(openApi30);
        try {
            Object mapper = (Object) handles.mapper.invokeExact();
            return (String) handles.write.invokeExact(mapper, value);
        } catch (RuntimeException | Error failure) {
            throw failure;
        } catch (Throwable failure) {
            throw new IllegalArgumentException(failure.getMessage(), failure);
        }
    }

    /** The resolved handles, or the reason they could not be resolved (reported on every use). */
    private record Handles(MethodHandle mapper, MethodHandle read, MethodHandle write, RuntimeException failure) {

        private static final class V31 {
            static final Handles INSTANCE = resolve(JSON31);
        }

        private static final class V30 {
            static final Handles INSTANCE = resolve(JSON30);
        }

        static Handles get(boolean openApi30) {
            Handles handles = openApi30 ? V30.INSTANCE : V31.INSTANCE;
            if (handles.failure != null) {
                throw handles.failure;
            }
            return handles;
        }

        private static Handles resolve(String json) {
            try {
                Method mapperMethod = Class.forName(json, false, SwaggerJson31.class.getClassLoader())
                        .getMethod("mapper");
                Class<?> mapperType = mapperMethod.getReturnType();
                MethodHandles.Lookup lookup = MethodHandles.publicLookup();
                MethodHandle mapper = lookup.unreflect(mapperMethod).asType(MethodType.methodType(Object.class));
                MethodHandle read = lookup.findVirtual(mapperType, "readValue",
                                MethodType.methodType(Object.class, byte[].class, Class.class))
                        .asType(MethodType.methodType(Object.class, Object.class, byte[].class, Class.class));
                MethodHandle write = lookup.findVirtual(mapperType, "writeValueAsString",
                                MethodType.methodType(String.class, Object.class))
                        .asType(MethodType.methodType(String.class, Object.class, Object.class));
                return new Handles(mapper, read, write, null);
            } catch (ReflectiveOperationException | LinkageError failure) {
                return new Handles(null, null, null, new IllegalStateException(
                        "swagger-core's " + json.substring(json.lastIndexOf('.') + 1)
                                + " mapper is not usable: " + failure, failure));
            }
        }
    }
}
