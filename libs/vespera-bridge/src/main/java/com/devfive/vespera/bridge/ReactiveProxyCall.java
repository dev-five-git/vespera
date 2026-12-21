package com.devfive.vespera.bridge;

import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.publisher.Mono;
import reactor.util.function.Tuple2;

import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import java.util.function.Function;
import java.util.function.Supplier;

/**
 * The per-request state of one {@link VesperaReactiveProxyHandler} exchange,
 * and the callbacks of its buffered path: one object instead of a capturing
 * lambda (and an {@code AtomicReference}) per Reactor stage.
 *
 * <ul>
 *   <li>{@link Function} — {@code onErrorResume} ({@link Throwable}: the
 *       proxy error, see {@link VesperaReactiveProxyHandler#fail}) and the
 *       {@code flatMap} continuations: a body read
 *       ({@link ReactiveRequestBody}: consumed-body check, then encode), a
 *       resolved principal ({@link VesperaPrincipal}), or both
 *       ({@link Tuple2}). The roles are told apart by the value's type, which
 *       cannot overlap.</li>
 *   <li>{@link Consumer} — {@code doOnNext} of the joined body (kept until it
 *       is encoded or released), {@code doFinally} (releases it) and the
 *       buffered write's {@code doOnSuccess} ({@code null}: report the
 *       outcome).</li>
 *   <li>{@link Runnable} — {@code doOnCancel}: the client went away; the
 *       outcome is reported ({@value VesperaReactiveProxyHandler#CLIENT_CLOSED_REQUEST})
 *       and a pending native dispatch is cancelled (its Rust handler aborts),
 *       in that order, as before.</li>
 *   <li>{@link Supplier} — the buffered response write, run under the
 *       request-id MDC.</li>
 * </ul>
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveProxyCall implements Function<Object, Mono<?>>, Consumer<Object>, Runnable, Supplier<Mono<Void>> {

    /** {@code defaultIfEmpty} marker of "no principal" (never forwarded; compared by identity). */
    static final VesperaPrincipal NO_PRINCIPAL = new VesperaPrincipal("", java.util.List.of(), java.util.Map.of());

    final VesperaReactiveProxyHandler handler;
    final ServerWebExchange exchange;
    final ServerHttpRequest request;
    final ReactiveProxyResponse out;
    final ProxyExchange px;
    final String method;
    String appName;
    String query;
    long declared;
    boolean streaming;
    boolean implicitStreaming;
    /** The joined body buffer until it is encoded or released (doOnNext / doFinally). */
    private volatile ReactiveRequestBody joined;
    /** Whether the consumed-body check already ran on the body being continued. */
    private boolean bodyChecked;
    /** The principal-free continuation: body read without a principal stage. */
    private boolean bodyOnly;
    /** The checked body, held while a principal resolves (bodyless requests). */
    private ReactiveRequestBody knownBody;
    /** A dispatch still pending in Rust (buffered path), cancelled when the client goes away. */
    private volatile CompletableFuture<byte[]> nativeResult;
    /** The completed buffered wire response, written by {@link #get()}. */
    private byte[] bufferedWire;
    private long responseCap;

    ReactiveProxyCall(VesperaReactiveProxyHandler handler, ServerWebExchange exchange, ReactiveProxyResponse out,
            ProxyExchange px, String method) {
        this.handler = handler;
        this.exchange = exchange;
        this.request = exchange.getRequest();
        this.out = out;
        this.px = px;
        this.method = method;
    }

    /** This object as a typed callback (the roles are erased to one {@code apply}). */
    @SuppressWarnings("unchecked")
    <T, R> Function<T, Mono<R>> fn() {
        return (Function<T, Mono<R>>) (Function<?, ?>) this;
    }

    /** This object as a typed consumer. */
    @SuppressWarnings("unchecked")
    <T> Consumer<T> consumer() {
        return (Consumer<T>) (Consumer<?>) this;
    }

    /**
     * Body read (and, with a principal resolver, principal resolution), then
     * encode and dispatch. A provably bodyless request skips the body read.
     */
    Mono<Void> start(boolean bodyless, boolean resolvePrincipal) {
        if (bodyless) {
            if (!resolvePrincipal) {
                return encodeAndSend(ReactiveRequestBody.EMPTY, null);
            }
            knownBody = ReactiveRequestBody.EMPTY;
            return principal().flatMap(fn());
        }
        long cap = handler.maxBufferedRequestBytes;
        Mono<ReactiveRequestBody> read = ReactiveRequestBody.readRequestBody(request, declared, cap)
                .doOnNext(consumer())
                .onErrorResume(IllegalStateException.class,
                        failure -> ReactiveFormBodySupport.secondMultipartRead(exchange, failure)
                                .map(ReactiveRequestBody::of));
        Mono<Void> flow;
        if (!resolvePrincipal) {
            bodyOnly = true;
            flow = read.flatMap(fn());
        } else {
            Mono<ReactiveRequestBody> checked = read.flatMap(fn());
            flow = Mono.zip(checked, principal()).flatMap(fn());
        }
        return flow.doFinally(consumer());
    }

    /**
     * The resolver's principal, {@link #NO_PRINCIPAL} when it has none. Resolved
     * while the request is assembled (under the request-id MDC); a resolver that
     * throws fails the request like an error signal would (proxy {@code 500}).
     */
    private Mono<VesperaPrincipal> principal() {
        Mono<VesperaPrincipal> resolved = handler.principalResolver.resolvePrincipal(exchange);
        return resolved == null ? Mono.just(NO_PRINCIPAL) : resolved.defaultIfEmpty(NO_PRINCIPAL);
    }

    @Override
    public Mono<?> apply(Object value) {
        if (value instanceof Throwable failure) {
            return handler.fail(out, px, failure);
        }
        if (value instanceof ReactiveRequestBody read) {
            return continueBody(read);
        }
        if (value instanceof Tuple2<?, ?> parts) {
            return encodeAndSend((ReactiveRequestBody) parts.getT1(), principalOrNull(parts.getT2()));
        }
        // A principal for a body that is already known (bodyless request).
        return encodeAndSend(knownBody, principalOrNull(value));
    }

    private static VesperaPrincipal principalOrNull(Object principal) {
        return principal == NO_PRINCIPAL ? null : (VesperaPrincipal) principal;
    }

    /**
     * The consumed-body checks (form recovery, multipart rejection, the
     * short-body guard) once per body: a complete body, and an empty one
     * nothing could have consumed ({@link ReactiveRequestBody#consumedBodyCheckNeeded}),
     * continues synchronously; a short one goes through
     * {@link VesperaReactiveProxyHandler#checkConsumedBody}. Without a
     * principal stage the checked body is then encoded; with one it is handed
     * to the {@code zip}.
     */
    private Mono<?> continueBody(ReactiveRequestBody read) {
        if (!bodyChecked) {
            bodyChecked = true;
            if (ReactiveRequestBody.consumedBodyCheckNeeded(exchange, read.length(), declared)) {
                Mono<ReactiveRequestBody> checked =
                        ReactiveRequestBody.checkConsumedBody(exchange, read, declared);
                return bodyOnly ? checked.flatMap(fn()) : checked;
            }
        }
        return bodyOnly ? encodeAndSend(read, null) : Mono.just(read);
    }

    /** Encode the wire request (the body copied once, straight into it) and dispatch. */
    private Mono<Void> encodeAndSend(ReactiveRequestBody body, VesperaPrincipal principal) {
        int bodyLength = body.length();
        // A rebuilt form body can differ in length from the declared one.
        String contentLength = declared >= 0 && bodyLength != declared ? Integer.toString(bodyLength) : null;
        VesperaBridge.HeaderSource headers = new ReactiveHeaderSource(request, handler.appSelectionHeader,
                handler.requestIdHeaderLower, px.requestId, principal, contentLength);
        byte[] wire;
        try {
            wire = VesperaWireCodec.encodeRequest(appName, method, px.path, query, headers, bodyLength, body);
        } finally {
            body.release();
        }
        if (streaming) {
            return handler.stream(this, wire, false);
        }
        return implicitStreaming ? handler.stream(this, wire, true) : buffered(wire);
    }

    /**
     * Buffered dispatch over the non-blocking async symbol. A future already
     * complete when it returns (a handler that never waited) is written on
     * the current thread — the request thread that called
     * {@code dispatchAsync}, never a Tokio worker, since no completion has
     * run yet — without a {@code publishOn} hop. A pending one is written on
     * the completion scheduler (the future completes on a Rust Tokio worker:
     * never run the response build there); cancelling it (client disconnect)
     * cancels the native future, which aborts the Rust handler.
     */
    Mono<Void> buffered(byte[] wire) {
        px.reachedRust = true;
        responseCap = VesperaReactiveProxyHandler.javaResponseCap(handler.maxBufferedResponseBytes);
        CompletableFuture<byte[]> result = handler.transport.dispatchAsync(wire);
        if (result.isDone() && !result.isCompletedExceptionally()) {
            bufferedWire = result.join();
            return ProxyExchange.withMdc(px.requestId, this);
        }
        nativeResult = result;
        return Mono.fromFuture(result)
                .publishOn(handler.completionScheduler)
                .flatMap(wireResponse -> {
                    bufferedWire = wireResponse;
                    return ProxyExchange.withMdc(px.requestId, this);
                });
    }

    /** The buffered response write (under the request-id MDC). */
    @Override
    public Mono<Void> get() {
        byte[] wire = bufferedWire;
        bufferedWire = null;
        return VesperaReactiveProxyHandler.writeBuffered(wire, out, px, method, responseCap, consumer());
    }

    @Override
    public void accept(Object value) {
        if (value instanceof ReactiveRequestBody read) {
            joined = read; // doOnNext: owned until encoded (encodeAndSend) or released (doFinally)
            return;
        }
        if (value == null) {
            // doOnSuccess of the buffered write: the response is complete.
            px.complete(out.status(), out.panicked());
            return;
        }
        // doFinally: release a joined body no stage encoded (error, principal failure, cancel).
        ReactiveRequestBody read = joined;
        if (read != null) {
            joined = null;
            read.release();
        }
    }

    /** The client cancelled: report it, then cancel a native dispatch still pending in Rust. */
    @Override
    public void run() {
        // Only a Rust answer that already arrived can teach its app tag (an answered
        // stream does); a request still queued, unread or pending in a buffered dispatch
        // cannot, so a name that is not allowlisted is tagged UNKNOWN.
        px.completeCancelled(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST, out.panicked());
        CompletableFuture<byte[]> pending = nativeResult;
        if (pending != null) {
            pending.cancel(false);
        }
    }
}
