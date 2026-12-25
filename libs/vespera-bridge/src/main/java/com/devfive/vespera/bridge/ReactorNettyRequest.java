package com.devfive.vespera.bridge;

import org.springframework.http.server.reactive.AbstractServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import reactor.core.Disposable;

import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.reflect.Method;
import java.util.Iterator;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

/**
 * The raw header entries of a request served by reactor-netty, and its connection.
 *
 * <p>Spring's {@code HttpHeaders} view of Netty's headers answers
 * {@code forEach} with a set of the names, then one lookup, one list and one
 * wrapper per name; the entries themselves are one linked list that is walked
 * with one iterator object. The bridge compiles without reactor-netty and
 * Netty (they arrive with the application), so the three methods involved are
 * bound once as method handles, through spring-web's class loader, the one its
 * reactor adapter resolves them with.
 *
 * <p>It is also what tells that the client is gone ({@link #connectionClosed})
 * and which thread the response is written on ({@link #eventLoop}).
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactorNettyRequest {
    private ReactorNettyRequest() {}

    /** Spring's adapter over a reactor-netty request; {@code null} when anything below is missing. */
    private static final Class<?> ADAPTER;
    /** {@code reactor.netty.http.server.HttpServerRequest#requestHeaders()}. */
    private static final MethodHandle REQUEST_HEADERS;
    /** {@code io.netty.handler.codec.http.HttpHeaders#size()}. */
    private static final MethodHandle SIZE;
    /** {@code io.netty.handler.codec.http.HttpHeaders#iteratorCharSequence()}. */
    private static final MethodHandle ENTRIES;

    static {
        Class<?> adapter = null;
        MethodHandle requestHeaders = null;
        MethodHandle size = null;
        MethodHandle entries = null;
        try {
            ClassLoader loader = ServerHttpRequest.class.getClassLoader();
            Method headers = Class.forName("reactor.netty.http.server.HttpServerRequest", false, loader)
                    .getMethod("requestHeaders");
            MethodHandles.Lookup lookup = MethodHandles.publicLookup();
            requestHeaders = lookup.unreflect(headers)
                    .asType(MethodType.methodType(Object.class, Object.class));
            size = lookup.unreflect(headers.getReturnType().getMethod("size"))
                    .asType(MethodType.methodType(int.class, Object.class));
            entries = lookup.unreflect(headers.getReturnType().getMethod("iteratorCharSequence"))
                    .asType(MethodType.methodType(Iterator.class, Object.class));
            adapter = Class.forName(
                    "org.springframework.http.server.reactive.ReactorServerHttpRequest", false, loader);
        } catch (ReflectiveOperationException | RuntimeException | LinkageError unavailable) {
            // Another server, or a native image without the metadata: HttpHeaders.forEach is used.
            adapter = null;
        }
        ADAPTER = adapter;
        REQUEST_HEADERS = requestHeaders;
        SIZE = size;
        ENTRIES = entries;
    }

    /**
     * The Netty headers {@code request.getHeaders()} is the live view of, or
     * {@code null} when that is not known for certain: another server, a
     * mutated request (a new header map over the original native request), or a
     * decorator that shows other headers than the request it wraps (Spring
     * Security's firewall, whose view validates every value it hands out).
     */
    static Object headers(ServerHttpRequest request) {
        ServerHttpRequest inner = request;
        while (inner.getClass() != ADAPTER) {
            if (!(inner instanceof ServerHttpRequestDecorator decorator)) {
                return null;
            }
            inner = decorator.getDelegate();
        }
        if (inner.getHeaders() != request.getHeaders()) {
            return null;
        }
        Object nativeRequest = ((AbstractServerHttpRequest) inner).getNativeRequest();
        try {
            return (Object) REQUEST_HEADERS.invokeExact(nativeRequest);
        } catch (Throwable failure) {
            throw unchecked(failure);
        }
    }

    /** Whether {@code request} is what the server received: neither decorated nor mutated by a filter. */
    static boolean isReceived(ServerHttpRequest request) {
        return request.getClass() == ADAPTER;
    }

    /**
     * Whether the connection (the stream, on HTTP/2) of {@code request} is closed, or the server has
     * answered the request itself; {@code false} when its server does not tell. The native request of
     * reactor-netty is the exchange's {@link Disposable} connection.
     */
    static boolean connectionClosed(ServerHttpRequest request) {
        return nativeRequest(request) instanceof Disposable netty && netty.isDisposed();
    }

    /**
     * Whether {@code failure} ended a body because its client took longer to send it than the server
     * waits ({@code HttpServer.readTimeout}, {@code requestTimeout}).
     */
    static boolean timedOut(Throwable failure) {
        return switch (failure.getClass().getName()) {
            case "io.netty.handler.timeout.ReadTimeoutException",
                    "reactor.netty.http.server.RequestTimeoutException" -> true;
            default -> false;
        };
    }

    /** The class of a request that refused to show a native one: it is asked once, each refusal is an exception. */
    private static volatile Class<?> refusing;

    /** What the server gave Spring; {@code null} for a request of no server (a mock, somebody's own class). */
    private static Object nativeRequest(ServerHttpRequest request) {
        ServerHttpRequest inner = request;
        while (inner instanceof ServerHttpRequestDecorator decorator) {
            inner = decorator.getDelegate();
        }
        if (!(inner instanceof AbstractServerHttpRequest received) || inner.getClass() == refusing) {
            return null;
        }
        try {
            return received.getNativeRequest();
        } catch (RuntimeException noServer) {
            refusing = inner.getClass();
            return null;
        }
    }

    /**
     * The event loop of the connection of {@code request}; {@code null} when its server has none to
     * show, or no longer: once an exchange is over (its client left), reactor-netty puts a channel in
     * the place of the connection that is registered to no loop.
     */
    static Executor eventLoop(ServerHttpRequest request) {
        Object connection = nativeRequest(request);
        if (!EventLoop.CONNECTION.isInstance(connection)) {
            return null;
        }
        try {
            Object channel = (Object) EventLoop.CHANNEL.invokeExact(connection);
            return (Executor) EventLoop.OF_CHANNEL.invokeExact(channel);
        } catch (IllegalStateException unregistered) {
            return null;
        } catch (Throwable failure) {
            throw unchecked(failure);
        }
    }

    /** Whether the current thread is that of {@code eventLoop} (one of {@link #eventLoop}). */
    static boolean isCurrentThread(Executor eventLoop) {
        try {
            return (boolean) EventLoop.IS_CURRENT_THREAD.invokeExact(eventLoop);
        } catch (Throwable failure) {
            throw unchecked(failure);
        }
    }

    /**
     * Run {@code task} on {@code eventLoop} (one of {@link #eventLoop}), whose thread this is, but not
     * before the loop has looked at its connections again. While it reads input that is right after it. In a
     * task it is later than {@code execute}: a loop goes on with its tasks, and with those they add, for up
     * to a second (Netty 4.2) before it reads again, so a client that pipelines requests, each one answered
     * by a task that starts the next, would keep every other connection waiting that long. A scheduled task
     * is only taken up when such a run of tasks begins.
     */
    static void executeAfterInput(Executor eventLoop, Runnable task) {
        // Netty's EventLoop is one.
        ((ScheduledExecutorService) eventLoop).schedule(task, 0, TimeUnit.NANOSECONDS);
    }

    /** The way from a native request to the event loop of its connection. */
    private static final class EventLoop {
        /** {@code reactor.netty.DisposableChannel}; a class of the bridge's own when anything below is missing. */
        private static final Class<?> CONNECTION;
        /** {@code reactor.netty.DisposableChannel#channel()}. */
        private static final MethodHandle CHANNEL;
        /** {@code io.netty.channel.Channel#eventLoop()}. */
        private static final MethodHandle OF_CHANNEL;
        /** {@code io.netty.util.concurrent.EventExecutor#inEventLoop()}. */
        private static final MethodHandle IS_CURRENT_THREAD;

        static {
            Class<?> connection = EventLoop.class;
            MethodHandle ofConnection = null;
            MethodHandle ofChannel = null;
            MethodHandle isCurrentThread = null;
            try {
                Class<?> type = Class.forName(
                        "reactor.netty.DisposableChannel", false, ServerHttpRequest.class.getClassLoader());
                Method channel = type.getMethod("channel");
                Method eventLoop = channel.getReturnType().getMethod("eventLoop");
                MethodHandles.Lookup lookup = MethodHandles.publicLookup();
                ofConnection = lookup.unreflect(channel)
                        .asType(MethodType.methodType(Object.class, Object.class));
                ofChannel = lookup.unreflect(eventLoop)
                        .asType(MethodType.methodType(Executor.class, Object.class));
                isCurrentThread = lookup.unreflect(eventLoop.getReturnType().getMethod("inEventLoop"))
                        .asType(MethodType.methodType(boolean.class, Executor.class));
                connection = type;
            } catch (ReflectiveOperationException | RuntimeException | LinkageError unavailable) {
                // Another server, or a native image without the metadata: responses are
                // written on the thread that has them.
                connection = EventLoop.class;
            }
            CONNECTION = connection;
            CHANNEL = ofConnection;
            OF_CHANNEL = ofChannel;
            IS_CURRENT_THREAD = isCurrentThread;
        }
    }

    /** Number of header entries of {@link #headers}. */
    static int size(Object nettyHeaders) {
        try {
            return (int) SIZE.invokeExact(nettyHeaders);
        } catch (Throwable failure) {
            throw unchecked(failure);
        }
    }

    /** The entries of {@link #headers} in the order they were received: one per field line. */
    @SuppressWarnings("unchecked")
    static Iterator<Map.Entry<CharSequence, CharSequence>> entries(Object nettyHeaders) {
        try {
            Iterator<?> entries = (Iterator<?>) ENTRIES.invokeExact(nettyHeaders);
            return (Iterator<Map.Entry<CharSequence, CharSequence>>) entries;
        } catch (Throwable failure) {
            throw unchecked(failure);
        }
    }

    /** None of the methods declares a checked exception. */
    private static RuntimeException unchecked(Throwable failure) {
        if (failure instanceof Error error) {
            throw error;
        }
        return failure instanceof RuntimeException runtime ? runtime : new IllegalStateException(failure);
    }
}
