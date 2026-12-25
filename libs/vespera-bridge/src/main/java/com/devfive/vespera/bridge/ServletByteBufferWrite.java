package com.devfive.vespera.bridge;

import jakarta.servlet.ServletOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;

/**
 * Servlet 6.1 {@code ServletOutputStream.write(ByteBuffer)} (Spring Boot 4 /
 * Tomcat 11) for the DIRECT response body: the pooled direct buffer goes
 * straight to the container instead of through a per-thread heap scratch
 * (one copy fewer per response). Servlet 6.0 (Boot 3) has no such method:
 * {@link #tryWrite} always declines there, as it does without the Servlet API.
 *
 * <p>Only a stream class that <em>overrides</em> {@code write(ByteBuffer)} is
 * used: the API's default implementation copies a direct buffer into a fresh
 * heap array of the whole remaining size per call, worse than the scratch.
 * Tomcat 11's {@code CoyoteOutputStream} overrides it with
 * {@code OutputBuffer.write(ByteBuffer)}, which copies the bytes straight into
 * its own response buffer ({@code ByteBuffer.put}) or, for a chunk larger than
 * that buffer, hands a slice of the caller's buffer to the socket without any
 * copy. A filter that wraps the stream without overriding the method falls back
 * to the scratch copy, and so does a GraalVM native image that was not told of
 * the container's class ({@link VesperaBridgeRuntimeHints}).
 * {@code -Dvespera.direct.servletByteBufferWrite=false} turns it off.
 */
final class ServletByteBufferWrite {
    private ServletByteBufferWrite() {}

    /** Whether Servlet 6.1 is there to be used. */
    private static final boolean AVAILABLE =
            !"false".equalsIgnoreCase(System.getProperty("vespera.direct.servletByteBufferWrite")) && isServlet61();

    /** Per stream class: whether it overrides {@code write(ByteBuffer)}. */
    private static final ClassValue<Boolean> OVERRIDES = new ClassValue<>() {
        @Override
        protected Boolean computeValue(Class<?> type) {
            return overridesWrite(type);
        }
    };

    private static boolean isServlet61() {
        try {
            return Servlet.hasMethod();
        } catch (LinkageError noServletApi) {
            return false;
        }
    }

    static boolean overridesWrite(Class<?> type) {
        try {
            return !type.getMethod("write", ByteBuffer.class).getDeclaringClass().getName()
                    .equals("jakarta.servlet.ServletOutputStream");
        } catch (ReflectiveOperationException | RuntimeException | LinkageError unknown) {
            return false;
        }
    }

    /** Whether the Servlet 6.1 method is available (tests). */
    static boolean available() {
        return AVAILABLE;
    }

    /**
     * Write {@code body}'s remaining bytes with {@code out.write(ByteBuffer)}
     * when {@code out} supports it without a heap copy; {@code false} (nothing
     * written, {@code body} untouched) otherwise.
     */
    static boolean tryWrite(OutputStream out, ByteBuffer body) throws IOException {
        return AVAILABLE && Servlet.tryWrite(out, body);
    }

    /** What is linked against the Servlet API, which only an application with a servlet container has. */
    private static final class Servlet {
        private Servlet() {}

        static boolean hasMethod() {
            try {
                // Constant arguments: a native image finds the method by itself.
                ServletOutputStream.class.getMethod("write", ByteBuffer.class);
                return true;
            } catch (NoSuchMethodException servlet60) {
                return false;
            }
        }

        static boolean tryWrite(OutputStream out, ByteBuffer body) throws IOException {
            if (!(out instanceof ServletOutputStream stream) || !OVERRIDES.get(out.getClass())) {
                return false;
            }
            stream.write(body);
            return true;
        }
    }
}
