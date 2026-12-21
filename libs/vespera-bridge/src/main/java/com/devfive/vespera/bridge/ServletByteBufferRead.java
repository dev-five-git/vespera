package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.nio.ByteBuffer;

/**
 * Servlet 6.1 {@code ServletInputStream.read(ByteBuffer)} (Spring Boot 4 /
 * Tomcat 11) for the DIRECT request body: the container copies from its own
 * input buffer straight into the pooled direct request buffer, instead of into
 * a heap array that is then copied again. The read twin of
 * {@link ServletByteBufferWrite}: resolved once through a method handle, so the
 * bridge has no compile-time dependency on Servlet 6.1 and still runs on
 * Servlet 6.0 (Boot 3), where {@link #takes} is always {@code false}.
 *
 * <p>Only a stream class that <em>overrides</em> {@code read(ByteBuffer)} is
 * used: the API's default implementation reads into a fresh heap array of the
 * buffer's whole remaining size per call. Tomcat 11's
 * {@code CoyoteInputStream} overrides it ({@code InputBuffer.read(ByteBuffer)},
 * one {@code ByteBuffer.put} from its read buffer) and, in blocking mode,
 * blocks like {@code read(byte[])} does. Tomcat leaves the buffer positioned on
 * the bytes it stored instead of behind them, so callers go by the returned
 * count only ({@link DirectBodyCopy#readInto}; {@code TomcatDirectBodyTest}
 * runs it against the real container). A request wrapper whose stream does
 * not override the method (a caching or decoding filter) takes the per-thread
 * scratch copy. {@code -Dvespera.direct.servletByteBufferRead=false} turns it
 * off.
 */
final class ServletByteBufferRead {
    private ServletByteBufferRead() {}

    private static final Class<?> SERVLET_INPUT_STREAM = servletInputStream();
    /** {@code (InputStream, ByteBuffer) int}, or {@code null} without Servlet 6.1. */
    private static final MethodHandle READ = resolveRead();

    /** Per stream class: whether it overrides {@code read(ByteBuffer)}. */
    private static final ClassValue<Boolean> OVERRIDES = new ClassValue<>() {
        @Override
        protected Boolean computeValue(Class<?> type) {
            return overridesRead(type);
        }
    };

    private static Class<?> servletInputStream() {
        try {
            return Class.forName("jakarta.servlet.ServletInputStream", false,
                    ServletByteBufferRead.class.getClassLoader());
        } catch (ClassNotFoundException | LinkageError noServletApi) {
            return null;
        }
    }

    private static MethodHandle resolveRead() {
        if (SERVLET_INPUT_STREAM == null
                || "false".equalsIgnoreCase(System.getProperty("vespera.direct.servletByteBufferRead"))) {
            return null;
        }
        try {
            return MethodHandles.publicLookup()
                    .findVirtual(SERVLET_INPUT_STREAM, "read",
                            MethodType.methodType(int.class, ByteBuffer.class))
                    .asType(MethodType.methodType(int.class, InputStream.class, ByteBuffer.class));
        } catch (ReflectiveOperationException | RuntimeException | LinkageError servlet60) {
            // Servlet 6.0 (no such method), or a native image without metadata.
            return null;
        }
    }

    static boolean overridesRead(Class<?> type) {
        try {
            return type.getMethod("read", ByteBuffer.class).getDeclaringClass() != SERVLET_INPUT_STREAM;
        } catch (ReflectiveOperationException | RuntimeException | LinkageError unknown) {
            return false;
        }
    }

    /** Whether the Servlet 6.1 method is available (tests). */
    static boolean available() {
        return READ != null;
    }

    /** Whether {@link #read} may be used on {@code in}: it takes a buffer without a heap copy of its own. */
    static boolean takes(InputStream in) {
        return READ != null && SERVLET_INPUT_STREAM.isInstance(in) && OVERRIDES.get(in.getClass());
    }

    /**
     * {@code in.read(target)}; only for a stream {@link #takes} accepted. The
     * bytes are stored from {@code target}'s position on; where its position
     * and limit are afterwards depends on the container (see the class
     * comment), so the caller must not read them.
     */
    static int read(InputStream in, ByteBuffer target) throws IOException {
        try {
            return (int) READ.invokeExact(in, target);
        } catch (IOException | RuntimeException | Error failure) {
            throw failure;
        } catch (Throwable checked) {
            throw new IOException(checked);
        }
    }
}
