package com.devfive.vespera.bridge;

import jakarta.servlet.ServletInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;

/**
 * Servlet 6.1 {@code ServletInputStream.read(ByteBuffer)} (Spring Boot 4 /
 * Tomcat 11) for the DIRECT request body: the container copies from its own
 * input buffer straight into the pooled direct request buffer, instead of into
 * a heap array that is then copied again. The read twin of
 * {@link ServletByteBufferWrite}: Servlet 6.0 (Boot 3) has no such method, and
 * {@link #takes} is always {@code false} there, as it is without the Servlet API.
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
 * scratch copy, and so does a GraalVM native image that was not told of the
 * container's class ({@link VesperaBridgeRuntimeHints}).
 * {@code -Dvespera.direct.servletByteBufferRead=false} turns it off.
 */
final class ServletByteBufferRead {
    private ServletByteBufferRead() {}

    /** Whether Servlet 6.1 is there to be used. */
    private static final boolean AVAILABLE =
            !"false".equalsIgnoreCase(System.getProperty("vespera.direct.servletByteBufferRead")) && isServlet61();

    /** Per stream class: whether it overrides {@code read(ByteBuffer)}. */
    private static final ClassValue<Boolean> OVERRIDES = new ClassValue<>() {
        @Override
        protected Boolean computeValue(Class<?> type) {
            return overridesRead(type);
        }
    };

    private static boolean isServlet61() {
        try {
            return Servlet.hasMethod();
        } catch (LinkageError noServletApi) {
            return false;
        }
    }

    static boolean overridesRead(Class<?> type) {
        try {
            return !type.getMethod("read", ByteBuffer.class).getDeclaringClass().getName()
                    .equals("jakarta.servlet.ServletInputStream");
        } catch (ReflectiveOperationException | RuntimeException | LinkageError unknown) {
            return false;
        }
    }

    /** Whether the Servlet 6.1 method is available (tests). */
    static boolean available() {
        return AVAILABLE;
    }

    /** Whether {@link #read} may be used on {@code in}: it takes a buffer without a heap copy of its own. */
    static boolean takes(InputStream in) {
        return AVAILABLE && Servlet.is(in) && OVERRIDES.get(in.getClass());
    }

    /**
     * {@code in.read(target)}; only for a stream {@link #takes} accepted. The
     * bytes are stored from {@code target}'s position on; where its position
     * and limit are afterwards depends on the container (see the class
     * comment), so the caller must not read them.
     */
    static int read(InputStream in, ByteBuffer target) throws IOException {
        return Servlet.read(in, target);
    }

    /** What is linked against the Servlet API, which only an application with a servlet container has. */
    private static final class Servlet {
        private Servlet() {}

        static boolean hasMethod() {
            try {
                // Constant arguments: a native image finds the method by itself.
                ServletInputStream.class.getMethod("read", ByteBuffer.class);
                return true;
            } catch (NoSuchMethodException servlet60) {
                return false;
            }
        }

        static boolean is(InputStream in) {
            return in instanceof ServletInputStream;
        }

        static int read(InputStream in, ByteBuffer target) throws IOException {
            return ((ServletInputStream) in).read(target);
        }
    }
}
