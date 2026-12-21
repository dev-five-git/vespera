package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.OutputStream;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.nio.ByteBuffer;

/**
 * Servlet 6.1 {@code ServletOutputStream.write(ByteBuffer)} (Spring Boot 4 /
 * Tomcat 11) for the DIRECT response body: the pooled direct buffer goes
 * straight to the container instead of through a per-thread heap scratch
 * (one copy fewer per response). Resolved once through a method handle, so
 * the bridge has no compile-time dependency on Servlet 6.1 and still runs on
 * Servlet 6.0 (Boot 3), where {@link #tryWrite} always declines.
 *
 * <p>Only a stream class that <em>overrides</em> {@code write(ByteBuffer)} is
 * used: the API's default implementation copies a direct buffer into a fresh
 * heap array of the whole remaining size per call, worse than the scratch.
 * Tomcat 11's {@code CoyoteOutputStream} overrides it with
 * {@code OutputBuffer.write(ByteBuffer)}, which copies the bytes straight into
 * its own response buffer ({@code ByteBuffer.put}) or, for a chunk larger than
 * that buffer, hands a slice of the caller's buffer to the socket without any
 * copy. A filter that wraps the stream without overriding the method falls back
 * to the scratch copy. {@code -Dvespera.direct.servletByteBufferWrite=false}
 * turns it off.
 */
final class ServletByteBufferWrite {
    private ServletByteBufferWrite() {}

    private static final Class<?> SERVLET_OUTPUT_STREAM = servletOutputStream();
    /** {@code (OutputStream, ByteBuffer) void}, or {@code null} without Servlet 6.1. */
    private static final MethodHandle WRITE = resolveWrite();

    /** Per stream class: whether it overrides {@code write(ByteBuffer)}. */
    private static final ClassValue<Boolean> OVERRIDES = new ClassValue<>() {
        @Override
        protected Boolean computeValue(Class<?> type) {
            return overridesWrite(type);
        }
    };

    private static Class<?> servletOutputStream() {
        try {
            return Class.forName("jakarta.servlet.ServletOutputStream", false,
                    ServletByteBufferWrite.class.getClassLoader());
        } catch (ClassNotFoundException | LinkageError noServletApi) {
            return null;
        }
    }

    private static MethodHandle resolveWrite() {
        if (SERVLET_OUTPUT_STREAM == null
                || "false".equalsIgnoreCase(System.getProperty("vespera.direct.servletByteBufferWrite"))) {
            return null;
        }
        try {
            return MethodHandles.publicLookup()
                    .findVirtual(SERVLET_OUTPUT_STREAM, "write",
                            MethodType.methodType(void.class, ByteBuffer.class))
                    .asType(MethodType.methodType(void.class, OutputStream.class, ByteBuffer.class));
        } catch (ReflectiveOperationException | RuntimeException | LinkageError servlet60) {
            // Servlet 6.0 (no such method), or a native image without metadata.
            return null;
        }
    }

    static boolean overridesWrite(Class<?> type) {
        try {
            return type.getMethod("write", ByteBuffer.class).getDeclaringClass() != SERVLET_OUTPUT_STREAM;
        } catch (ReflectiveOperationException | RuntimeException | LinkageError unknown) {
            return false;
        }
    }

    /** Whether the Servlet 6.1 method is available (tests). */
    static boolean available() {
        return WRITE != null;
    }

    /**
     * Write {@code body}'s remaining bytes with {@code out.write(ByteBuffer)}
     * when {@code out} supports it without a heap copy; {@code false} (nothing
     * written, {@code body} untouched) otherwise.
     */
    static boolean tryWrite(OutputStream out, ByteBuffer body) throws IOException {
        if (out instanceof ProxyOutputStream proxied) {
            // The fast handler adapter's stream: straight to the container's.
            return proxied.tryWriteBuffer(body);
        }
        MethodHandle write = WRITE;
        if (write == null || !SERVLET_OUTPUT_STREAM.isInstance(out) || !OVERRIDES.get(out.getClass())) {
            return false;
        }
        try {
            write.invokeExact(out, body);
        } catch (IOException | RuntimeException | Error failure) {
            throw failure;
        } catch (Throwable checked) {
            throw new IOException(checked);
        }
        return true;
    }
}
