package com.devfive.vespera.bridge;

import io.netty.channel.EventLoop;
import io.netty.handler.codec.http.HttpHeaders;
import java.util.Iterator;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import org.springframework.http.server.reactive.AbstractServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import reactor.core.Disposable;
import reactor.netty.DisposableChannel;
import reactor.netty.http.server.HttpServerRequest;

/**
 * What the proxy asks of a request served by reactor-netty beyond Spring's API: its header lines as they
 * were received, its protocol, its connection and which thread the response is written on.
 *
 * <p>Spring's {@code HttpHeaders} view of Netty's headers answers
 * {@code forEach} with a set of the names, then one lookup, one list and one
 * wrapper per name; the entries themselves are one linked list that is walked
 * with one iterator object.
 *
 * <p>reactor-netty and Netty arrive with the application, or do not (WebFlux on another server): only
 * {@link Netty} is linked against them, and nothing touches it unless {@link #PRESENT}. Nothing is looked
 * up by name either. A GraalVM native image finds only the methods it was told of, and may answer the
 * call of another one with an {@link Error}.
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactorNettyRequest {
    private ReactorNettyRequest() {}

    /** Whether the application has what {@link Netty} is linked against. */
    private static final boolean PRESENT = present();

    private static boolean present() {
        try {
            return Netty.linked();
        } catch (LinkageError otherServer) {
            return false;
        }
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
        while (!isReceived(inner)) {
            if (!(inner instanceof ServerHttpRequestDecorator decorator)) {
                return null;
            }
            inner = decorator.getDelegate();
        }
        if (inner.getHeaders() != request.getHeaders()) {
            return null;
        }
        return Netty.headers(((AbstractServerHttpRequest) inner).getNativeRequest());
    }

    /** Number of header entries of {@link #headers}. */
    static int size(Object nettyHeaders) {
        return Netty.size(nettyHeaders);
    }

    /** The entries of {@link #headers} in the order they were received: one per field line. */
    static Iterator<Map.Entry<CharSequence, CharSequence>> entries(Object nettyHeaders) {
        return Netty.entries(nettyHeaders);
    }

    /** Spring's adapter over a reactor-netty request, once {@link #isReceived} met it. */
    private static Class<?> adapter;

    /**
     * Whether {@code request} is what reactor-netty received: neither decorated nor mutated by a filter. The
     * class Spring has for that is not public, so it is known by its name, and kept once it was seen.
     */
    static boolean isReceived(ServerHttpRequest request) {
        Class<?> type = request.getClass();
        return type == adapter || isAdapter(type);
    }

    private static boolean isAdapter(Class<?> type) {
        if (!PRESENT || !type.getName().equals(
                "org.springframework.http.server.reactive.ReactorServerHttpRequest")) {
            return false;
        }
        adapter = type;
        return true;
    }

    /** Whether the server of {@code request} is reactor-netty. */
    static boolean isNative(ServerHttpRequest request) {
        return PRESENT && Netty.isNative(nativeRequest(request));
    }

    /** Whether {@code request} came over HTTP/1.x; {@code false} when its server does not tell. */
    static boolean isHttp1(ServerHttpRequest request) {
        return PRESENT && Netty.isHttp1(nativeRequest(request));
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
        return PRESENT ? Netty.eventLoop(nativeRequest(request)) : null;
    }

    /** Whether the current thread is that of {@code eventLoop} (one of {@link #eventLoop}). */
    static boolean isCurrentThread(Executor eventLoop) {
        return Netty.isCurrentThread(eventLoop);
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

    /** The one class that is linked against reactor-netty and Netty. No signature shows a type of theirs. */
    private static final class Netty {
        private Netty() {}

        /** {@code true}, or a {@link LinkageError} from the first of these classes the application lacks. */
        static boolean linked() {
            return new Class<?>[] {HttpServerRequest.class, HttpHeaders.class, DisposableChannel.class,
                    EventLoop.class}.length > 0;
        }

        static Object headers(Object request) {
            return ((HttpServerRequest) request).requestHeaders();
        }

        static int size(Object headers) {
            return ((HttpHeaders) headers).size();
        }

        static Iterator<Map.Entry<CharSequence, CharSequence>> entries(Object headers) {
            return ((HttpHeaders) headers).iteratorCharSequence();
        }

        static boolean isNative(Object request) {
            return request instanceof HttpServerRequest;
        }

        static boolean isHttp1(Object request) {
            return request instanceof HttpServerRequest received
                    && received.version().text().startsWith("HTTP/1.");
        }

        static Executor eventLoop(Object connection) {
            if (!(connection instanceof DisposableChannel disposable)) {
                return null;
            }
            try {
                return disposable.channel().eventLoop();
            } catch (IllegalStateException unregistered) {
                return null;
            }
        }

        static boolean isCurrentThread(Executor eventLoop) {
            return ((EventLoop) eventLoop).inEventLoop();
        }
    }
}
