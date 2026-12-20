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
 * in both lines) are resolved once, from the type {@code mapper()} actually
 * returns. {@code Json31.mapper()} itself is called per use, so a mapper an
 * application installs with {@code Json31.mapper(ObjectMapper)} is honoured.
 *
 * <p>GraalVM: {@link VesperaSpringdocRuntimeHints} registers these methods.
 */
final class SwaggerJson31 {

    static final String JSON31 = "io.swagger.v3.core.util.Json31";
    /** The {@code ObjectMapper} types {@code Json31.mapper()} returns: Jackson 2, Jackson 3. */
    static final List<String> MAPPER_TYPES =
            List.of("com.fasterxml.jackson.databind.ObjectMapper", "tools.jackson.databind.ObjectMapper");

    private SwaggerJson31() {
    }

    /** {@code Json31.mapper().readValue(utf8Json, type)}: UTF-8 bytes, Jackson's fastest input (no String). */
    static <T> T read(byte[] utf8Json, Class<T> type) {
        Handles handles = Handles.get();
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
        Handles handles = Handles.get();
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

        private static final Handles INSTANCE = resolve();

        static Handles get() {
            if (INSTANCE.failure != null) {
                throw INSTANCE.failure;
            }
            return INSTANCE;
        }

        private static Handles resolve() {
            try {
                Method mapperMethod = Class.forName(JSON31, false, SwaggerJson31.class.getClassLoader())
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
                        "swagger-core's Json31 mapper is not usable: " + failure, failure));
            }
        }
    }
}
