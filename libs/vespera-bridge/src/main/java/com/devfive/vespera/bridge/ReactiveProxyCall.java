package com.devfive.vespera.bridge;

import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.slf4j.MDC;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.HttpStatus;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.CoreSubscriber;
import reactor.core.Exceptions;
import reactor.core.Fuseable;
import reactor.core.publisher.Hooks;
import reactor.core.publisher.Mono;
import reactor.core.publisher.Operators;
import reactor.util.context.Context;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicIntegerFieldUpdater;
import java.util.concurrent.atomic.AtomicReferenceFieldUpdater;
import java.util.function.BiConsumer;
import java.util.function.Function;
import java.util.function.Supplier;

/**
 * One {@link VesperaReactiveProxyHandler} exchange: the {@code Mono<Void>} the
 * handler returns and everything that happens for it once it is subscribed —
 * one object instead of an operator, a subscriber and a capturing lambda per
 * step.
 *
 * <ol>
 *   <li>{@link #subscribe}: the request is resolved and checked
 *       ({@link VesperaReactiveProxyHandler#dispatch}) under the request-id
 *       MDC;</li>
 *   <li>the inputs still missing are awaited: the body
 *       ({@link ReactiveRequestBody}, which collects itself), an asynchronous
 *       principal, the consumed-body checks of a short body ({@link Input}) —
 *       {@link #missing} counts them, they arrive in any order and from any
 *       thread;</li>
 *   <li>the wire request is encoded and dispatched ({@link #send}): buffered
 *       ({@link #buffered}) or streamed ({@link ReactiveStreamBody});</li>
 *   <li>the response write is subscribed ({@link #write}); this object is its
 *       subscriber.</li>
 * </ol>
 *
 * <p><strong>Threads.</strong> Whichever thread has the response, it is written
 * on the event loop of its connection ({@link #subscribeWrite}): the server
 * would hand every signal of a foreign thread over to that thread anyway, one
 * by one, and reactor-netty 1.2 (Spring Boot 3) can stop reading a connection
 * for good when a response is completed on another one.
 *
 * <p><strong>Poll first</strong> ({@code vespera.bridge.reactive-poll-first}).
 * The event loop runs the handler of a buffered request itself up to its first
 * wait ({@link #pollsHere} tells which ones). The answer of a handler that did
 * not wait takes the way of any other from there on, only without a Tokio
 * worker: a task of the loop writes it ({@link #resume}), never the
 * subscription. So nothing recurses, however many requests are answered at
 * once, and reactor-netty 1.2 does not stop reading a connection whose client
 * pipelines, as it does after a request that is answered within its own start.
 *
 * <p>Every failure, a {@link java.lang.Error} included, takes one way out:
 * {@link #fail}, which answers the proxy error ({@link
 * VesperaReactiveProxyHandler#fail}). The outcome is decided once
 * ({@link #state}); what else arrives later is dropped. {@link #cancel} (the
 * client went away) reports {@value
 * VesperaReactiveProxyHandler#CLIENT_CLOSED_REQUEST}, then stops whatever runs:
 * a native dispatch still pending in Rust is cancelled (its handler aborts).
 *
 * <p>The request is dispatched once. A second subscription gets the outcome of
 * the first, or an {@link IllegalStateException} while that one still runs.
 *
 * <p>Package-private: an internal collaborator of the reactive proxy.
 */
final class ReactiveProxyCall extends Mono<Void> implements CoreSubscriber<Void>, Subscription,
        ReactiveRequestBody.Reader, BiConsumer<byte[], Throwable>, Runnable, Supplier<Mono<Void>> {

    /** {@link #state}: not subscribed yet. */
    private static final int NEW = 0;
    private static final int RUNNING = 1;
    /** The outcome is decided: the response is complete, or a failure is being answered. */
    private static final int DECIDED = 2;
    /** {@link #actual} got its terminal signal ({@link #failure}, or a completion). */
    private static final int ENDED = 3;

    private static final AtomicIntegerFieldUpdater<ReactiveProxyCall> STATE =
            AtomicIntegerFieldUpdater.newUpdater(ReactiveProxyCall.class, "state");
    private static final AtomicIntegerFieldUpdater<ReactiveProxyCall> MISSING =
            AtomicIntegerFieldUpdater.newUpdater(ReactiveProxyCall.class, "missing");
    private static final AtomicReferenceFieldUpdater<ReactiveProxyCall, Subscription> WRITE =
            AtomicReferenceFieldUpdater.newUpdater(ReactiveProxyCall.class, Subscription.class, "write");

    /** Whether {@link Hooks} tells what {@link #propagates} asks: not before reactor-core 3.7.12 (Spring Boot 3.5.7). */
    private static final boolean TELLS = tells();

    private static boolean tells() {
        try {
            Hooks.isAutomaticContextPropagationEnabled();
            return true;
        } catch (NoSuchMethodError older) {
            return false;
        }
    }

    /**
     * Whether Reactor restores the thread-locals of this subscription around the
     * signal of a foreign thread, so that its operators have to carry the answer.
     * A Reactor that does not tell may: they carry it as well when it does not.
     * They carry it only that far: the write is subscribed within their signal
     * ({@link #subscribeHere}), not returned to them, because an operator drops a
     * JVM-fatal Error that is thrown in it and nobody would answer.
     */
    private static boolean propagates() {
        return !TELLS || Hooks.isAutomaticContextPropagationEnabled();
    }

    final VesperaReactiveProxyHandler handler;
    final ServerWebExchange exchange;
    final ReactiveProxyResponse out;
    final ProxyExchange px;

    // Filled in by VesperaReactiveProxyHandler.dispatch.
    ReactiveHeaderSource headers;
    long declared;
    boolean streaming;
    boolean implicitStreaming;
    /** {@code null} unless the request is the handshake of a WebSocket. */
    WebSocketTunnel webSocket;

    private CoreSubscriber<? super Void> actual;
    private volatile int state;
    /** Inputs that have not arrived yet; the last one to arrive sends the request. */
    private volatile int missing;
    /** The running response write; the cancelled subscription once the client went away. */
    private volatile Subscription write;
    private volatile ReactiveRequestBody body;
    private VesperaPrincipal principal;
    /** The principal that is not known at once, and the checks of a short body. */
    private volatile Input resolving;
    private volatile Input checking;
    /** A dispatch still pending in Rust (buffered path). */
    private volatile CompletableFuture<byte[]> pending;
    private volatile ReactiveStreamBody stream;
    /** The completed buffered wire response, written by {@link #get()}. */
    private byte[] answer;
    /** What ended the native dispatch, then the exchange, exceptionally. */
    private Throwable failure;

    ReactiveProxyCall(VesperaReactiveProxyHandler handler, ServerWebExchange exchange, ReactiveProxyResponse out,
            ProxyExchange px) {
        this.handler = handler;
        this.exchange = exchange;
        this.out = out;
        this.px = px;
    }

    /** This object with Reactor's assembly hooks applied, like any operator. */
    Mono<Void> assembled() {
        return onAssembly(this);
    }

    @Override
    public void subscribe(CoreSubscriber<? super Void> subscriber) {
        if (!STATE.compareAndSet(this, NEW, RUNNING)) {
            subscribedAgain(subscriber);
            return;
        }
        actual = subscriber;
        subscriber.onSubscribe(this);
        if (cancelled()) {
            return;
        }
        String requestId = px.requestId;
        String previousMdcId = null;
        if (requestId != null) {
            previousMdcId = MDC.get(VesperaProxyController.MDC_REQUEST_ID);
            MDC.put(VesperaProxyController.MDC_REQUEST_ID, requestId);
        }
        Mono<Void> response = null;
        Throwable thrown = null;
        try {
            response = handler.dispatch(this);
        } catch (RuntimeException | Error rejected) {
            thrown = rejected;
        } finally {
            if (requestId != null) {
                ProxyExchange.restoreMdc(previousMdcId);
            }
        }
        // Nothing below is ours alone (body, principal, response filters): outside the MDC scope.
        if (thrown != null) {
            fail(thrown);
        } else if (response != null) {
            write(response);
        } else if (missing != 0) {
            awaitInputs();
        }
    }

    private void subscribedAgain(CoreSubscriber<? super Void> subscriber) {
        if (state != ENDED) {
            Operators.error(subscriber, new IllegalStateException(
                    "this vespera proxy exchange is already being handled; it is dispatched once"));
        } else if (failure != null) {
            Operators.error(subscriber, failure);
        } else {
            Operators.complete(subscriber);
        }
    }

    @Override
    public Context currentContext() {
        return actual.currentContext();
    }

    private boolean cancelled() {
        return write == Operators.cancelledSubscription();
    }

    // ── Inputs ────────────────────────────────────────────────────────────

    /**
     * Send the request, or — when its body has to be read or its principal
     * arrives asynchronously — note what is {@link #missing} and answer
     * {@code null}. A provably bodyless request never touches the body: there
     * is none to read, nothing to recover or guard.
     */
    Mono<Void> start(boolean bodyless, ReactivePrincipalResolver principals) {
        int awaited = 0;
        // Resolved while the request is assembled (under the request-id MDC); a
        // resolver that throws fails the request like an error signal does.
        Mono<VesperaPrincipal> resolved = principals == null ? null : principals.resolvePrincipal(exchange);
        if (resolved instanceof Fuseable.ScalarCallable<?> known) {
            try {
                principal = (VesperaPrincipal) known.call();
            } catch (Exception failed) {
                return Mono.error(Exceptions.unwrap(failed));
            }
        } else if (resolved != null) {
            resolving = new Input(this, resolved);
            awaited++;
        }
        if (bodyless) {
            body = ReactiveRequestBody.EMPTY;
        } else {
            body = new ReactiveRequestBody(
                    this, declared, handler.maxBufferedRequestBytes, VesperaWireCodec.MAX_FRAME_BODY);
            awaited++;
        }
        missing = awaited;
        return awaited == 0 ? send() : null;
    }

    /** Subscribe what {@link #start} left missing. */
    private void awaitInputs() {
        Input principals = resolving;
        ReactiveRequestBody reading = body;
        try {
            if (reading != ReactiveRequestBody.EMPTY) {
                exchange.getRequest().getBody().subscribe((Subscriber<DataBuffer>) reading);
            }
            if (principals != null) {
                principals.subscribe();
            }
        } catch (RuntimeException | Error thrown) {
            fail(thrown);
        }
    }

    /** One of the inputs is there; the last one sends the request. */
    private void arrived() {
        if (MISSING.decrementAndGet(this) != 0) {
            return;
        }
        Mono<Void> response;
        try {
            response = send();
        } catch (RuntimeException | Error thrown) {
            fail(thrown);
            return;
        }
        if (response != null) {
            write(response);
        }
    }

    /**
     * The consumed-body checks (form recovery, multipart rejection, the
     * short-body guard) once per body: a complete body, and an empty one
     * nothing could have consumed ({@link ReactiveRequestBody#consumedBodyCheckNeeded}),
     * passes at once; a short one goes through
     * {@link ReactiveRequestBody#checkConsumedBody}.
     */
    @Override
    public void bodyRead(ReactiveRequestBody read) {
        body = read;
        if (!cancelled() && ReactorNettyRequest.connectionClosed(exchange.getRequest())) {
            // A part of a body: reactor-netty has answered 400 to a chunk it cannot read, and ends
            // the body as if that had been its last one. It does not cancel the exchange either.
            overWithoutUs(HttpStatus.BAD_REQUEST.value());
            return;
        }
        if (!ReactiveRequestBody.consumedBodyCheckNeeded(exchange, read.length(), declared)) {
            arrived();
            return;
        }
        try {
            Input checks = new Input(this, ReactiveRequestBody.checkConsumedBody(exchange, read, declared));
            checking = checks;
            checks.subscribe();
        } catch (RuntimeException | Error thrown) {
            fail(thrown);
        }
    }

    @Override
    public void bodyFailed(Throwable failed) {
        if (ReactiveFormBodySupport.multipartConsumed(exchange, failed)) {
            bodyRead(ReactiveRequestBody.EMPTY);
        } else if (failed instanceof ResponseStatusException) {
            fail(failed);
        } else if (ReactorNettyRequest.timedOut(failed)) {
            // At once: the server closes the connection next.
            fail(new ResponseStatusException(HttpStatus.REQUEST_TIMEOUT, BODY_TIMED_OUT, failed));
        } else {
            failUnlessTheClientLeft(failed, 2);
        }
    }

    /** Body of the {@code 408} for a request body that took longer than the server waits. */
    static final String BODY_TIMED_OUT = "request body timed out";

    /**
     * The body failed: a failure of this server, which the client is told, or a client that left.
     * reactor-netty tells the reader of the body first; it closes a connection that was reset after
     * that, and then cancels the exchange ({@link #cancel} reports it) in a task of the event loop.
     *
     * @param turns the tasks of the event loop to wait for that
     */
    private void failUnlessTheClientLeft(Throwable failed, int turns) {
        Executor loop = turns > 0 ? ReactorNettyRequest.eventLoop(exchange.getRequest()) : null;
        if (loop != null) {
            try {
                loop.execute(() -> failUnlessTheClientLeft(failed, turns - 1));
                return;
            } catch (RejectedExecutionException stopped) {
                // The server is stopping: nothing comes any more.
            }
        }
        if (!cancelled() && ReactorNettyRequest.connectionClosed(exchange.getRequest())) {
            overWithoutUs(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST);
        } else {
            fail(failed);
        }
    }

    /** The exchange is over before the request was sent, and nobody cancelled this call: report {@code status}. */
    private void overWithoutUs(int status) {
        if (!STATE.compareAndSet(this, RUNNING, DECIDED)) {
            return;
        }
        stopInputsAndStream();
        try {
            px.completeCancelled(status, out.panicked());
        } finally {
            end(null);
        }
    }

    /**
     * An input that arrives as a {@code Mono}: a principal that is not known
     * at once, or the checked body of a short one. Acts on the first value,
     * like {@code flatMap} does.
     */
    private static final class Input implements CoreSubscriber<Object> {
        private static final AtomicReferenceFieldUpdater<Input, Subscription> UPSTREAM =
                AtomicReferenceFieldUpdater.newUpdater(Input.class, Subscription.class, "upstream");

        private final ReactiveProxyCall call;
        private final Mono<?> source;
        private volatile Subscription upstream;
        private boolean done;

        Input(ReactiveProxyCall call, Mono<?> source) {
            this.call = call;
            this.source = source;
        }

        void subscribe() {
            source.subscribe((Subscriber<Object>) this);
        }

        @Override
        public Context currentContext() {
            return call.currentContext();
        }

        @Override
        public void onSubscribe(Subscription subscription) {
            if (Operators.setOnce(UPSTREAM, this, subscription)) {
                subscription.request(Long.MAX_VALUE);
            }
        }

        @Override
        public void onNext(Object value) {
            if (done) {
                return;
            }
            done = true;
            if (value instanceof ReactiveRequestBody checked) {
                call.body = checked;
            } else {
                call.principal = (VesperaPrincipal) value;
            }
            call.arrived();
        }

        @Override
        public void onError(Throwable failed) {
            if (done) {
                Operators.onErrorDropped(failed, currentContext());
                return;
            }
            done = true;
            call.fail(failed);
        }

        @Override
        public void onComplete() {
            if (!done) {
                // No principal: nothing is forwarded.
                done = true;
                call.arrived();
            }
        }

        void cancel() {
            Operators.terminate(UPSTREAM, this);
        }
    }

    // ── Dispatch ──────────────────────────────────────────────────────────

    /**
     * Encode the wire request (the body copied once, straight into it) and
     * dispatch. Answers the response write, or {@code null} when the response
     * arrives later (a pending dispatch, a stream).
     */
    private Mono<Void> send() {
        ReactiveRequestBody read = body;
        if (cancelled()) {
            // The client went away while the inputs arrived: never dispatched.
            read.release();
            return null;
        }
        int bodyLength = read.length();
        // A rebuilt form body can differ in length from the declared one.
        String contentLength = declared >= 0 && bodyLength != declared ? Integer.toString(bodyLength) : null;
        byte[] wire;
        try {
            wire = VesperaWireCodec.encodeRequest(px.app, px.method, px.path,
                    exchange.getRequest().getURI().getRawQuery(),
                    headers.with(principal, contentLength), bodyLength, read);
        } finally {
            read.release();
        }
        headers = null;
        if (streaming || implicitStreaming) {
            return handler.stream(this, wire, implicitStreaming);
        }
        return buffered(wire);
    }

    /** The response is {@code streamed}: whatever ends this exchange ends it too. */
    void streaming(ReactiveStreamBody streamed) {
        stream = streamed;
        if (cancelled()) {
            streamed.ended();
        }
    }

    /**
     * Buffered dispatch over the non-blocking async symbol. A future already
     * complete when it returns (a handler that never waited) is written on
     * the current thread — the request thread that called
     * {@code dispatchAsync}, never a Tokio worker, since no completion has
     * run yet — without a thread hop. A pending one is built and written on
     * the event loop of the connection, or on the completion scheduler of a
     * server without one (the future completes on a Rust Tokio worker: never
     * run the response build there); {@link #cancel} cancels the native
     * future, which aborts the Rust handler. A dispatch the event loop
     * {@linkplain #polled polled} itself goes on like a pending one, complete
     * or not.
     */
    Mono<Void> buffered(byte[] wire) {
        px.reachedRust = true;
        boolean polls = pollsHere(wire);
        CompletableFuture<byte[]> result = polls ? polled(wire)
                : webSocket != null ? handshake(wire) : handler.transport.dispatchAsync(wire);
        if (!polls && result.isDone() && !result.isCompletedExceptionally()) {
            answer = result.join();
            return ProxyExchange.withMdc(px.requestId, this);
        }
        pending = result;
        if (cancelled()) {
            result.cancel(false);
            return null;
        }
        if (propagates()) {
            Executor loop = ReactorNettyRequest.eventLoop(exchange.getRequest());
            Executor writer = polls ? task -> resume(loop, task) : loop;
            Mono<byte[]> completion = loop != null
                    ? Mono.fromFuture(result.thenApplyAsync(Function.identity(), writer))
                    : Mono.fromFuture(result).publishOn(handler.completionScheduler);
            return completion.flatMap(completed -> {
                answer = completed;
                run();
                return Mono.never();
            });
        }
        if (result instanceof AsyncDispatch.ListeningFuture listening) {
            listening.onComplete(this);
        } else {
            result.whenComplete(this);
        }
        return null;
    }

    /** {@link #buffered} for the handshake of a WebSocket. */
    private CompletableFuture<byte[]> handshake(byte[] wire) {
        try {
            return webSocket.open(wire);
        } catch (UnsatisfiedLinkError withoutTheFeature) {
            handler.webSockets.without("the native library was built without the feature `ws` of vespera");
            webSocket = null;
            return handler.transport.dispatchAsync(wire);
        }
    }

    /** Largest wire request a handler is polled with on the event loop. */
    static final int POLLED_WIRE_BYTES = 128 * 1024;

    /** How long an event loop runs handlers itself before it has to take up an answer again. */
    static final long POLL_NANOS = TimeUnit.MILLISECONDS.toNanos(1);

    /**
     * Whether this thread runs the handler up to its first wait: with
     * {@code vespera.bridge.reactive-poll-first}, on the event loop of the
     * connection. Not for a large request, nor for one that may turn out to be a
     * stream (a saturated pool sent it here): such a handler can keep the loop
     * for long without waiting. Nor once the handlers polled in this turn of the
     * loop took {@link #POLL_NANOS} together: HTTP/2 delivers a hundred requests of one
     * connection at once, and the other connections wait for all of them.
     */
    private boolean pollsHere(byte[] wire) {
        if (!handler.pollFirst || implicitStreaming || webSocket != null || wire.length > POLLED_WIRE_BYTES) {
            return false;
        }
        Executor loop = ReactorNettyRequest.eventLoop(exchange.getRequest());
        return loop != null && ReactorNettyRequest.isCurrentThread(loop)
                && BridgeThreadState.current().polledNanos < POLL_NANOS;
    }

    /** Dispatch from the event loop, on the time it has for that, under the MDC: the handler may call Java. */
    private CompletableFuture<byte[]> polled(byte[] wire) {
        long started = System.nanoTime();
        try {
            return ProxyExchange.withMdc(px.requestId, () -> handler.transport.dispatchOnEventLoop(wire));
        } finally {
            BridgeThreadState.current().polledNanos += System.nanoTime() - started;
        }
    }

    /** Run {@code task} on {@code loop}; an answer that loop gave itself only after it has read again. */
    private void resume(Executor loop, Runnable task) {
        if (handler.pollFirst && ReactorNettyRequest.isCurrentThread(loop)) {
            ReactorNettyRequest.executeAfterInput(loop, task);
        } else {
            loop.execute(task);
        }
    }

    /** The pending dispatch ended (on a Tokio worker): go on with it where the response is written. */
    @Override
    public void accept(byte[] completed, Throwable failed) {
        if (cancelled()) {
            return;
        }
        answer = completed;
        failure = failed instanceof CompletionException && failed.getCause() != null ? failed.getCause() : failed;
        Executor loop = ReactorNettyRequest.eventLoop(exchange.getRequest());
        try {
            if (loop != null) {
                resume(loop, this);
            } else {
                handler.completionScheduler.schedule(this);
            }
        } catch (RejectedExecutionException closed) {
            fail(closed);
        }
    }

    /** The completed dispatch, on the event loop or the completion scheduler. */
    @Override
    public void run() {
        if (handler.pollFirst) {
            BridgeThreadState.current().polledNanos = 0;
        }
        if (cancelled()) {
            // On its way here: the response may be another's by now (a filter's timeout answers it).
            return;
        }
        Throwable failed = failure;
        if (failed != null) {
            fail(failed);
            return;
        }
        Mono<Void> response;
        try {
            response = ProxyExchange.withMdc(px.requestId, this);
        } catch (RuntimeException | Error thrown) {
            fail(thrown);
            return;
        }
        write(response);
    }

    /** The buffered response write (under the request-id MDC). */
    @Override
    public Mono<Void> get() {
        byte[] wire = answer;
        answer = null;
        if (webSocket != null && WebSocketTunnel.accepted(wire)) {
            return handler.openWebSocket(this, wire);
        }
        return VesperaReactiveProxyHandler.writeBuffered(wire, out, px,
                VesperaReactiveProxyHandler.javaResponseCap(handler.maxBufferedResponseBytes));
    }

    // ── The response write, and the end ───────────────────────────────────

    /** Subscribe the response write; its outcome is the exchange's. */
    void write(Mono<Void> response) {
        subscribeWrite(response, this);
    }

    /**
     * Subscribe {@code response} on the event loop of the connection, at once on that thread. Not
     * when the call is cancelled on the way there: subscribing it takes the response from whoever
     * answers instead (a filter's timeout), even though nothing would be written.
     */
    private void subscribeWrite(Mono<Void> response, CoreSubscriber<Void> subscriber) {
        Executor loop = ReactorNettyRequest.eventLoop(exchange.getRequest());
        if (loop != null && !ReactorNettyRequest.isCurrentThread(loop)) {
            try {
                loop.execute(() -> {
                    if (!cancelled()) {
                        subscribeHere(response, subscriber);
                    }
                });
                return;
            } catch (RejectedExecutionException stopped) {
                // The server is stopping, the connection with it: what is written fails here.
            }
        }
        subscribeHere(response, subscriber);
    }

    private void subscribeHere(Mono<Void> response, CoreSubscriber<Void> subscriber) {
        try {
            response.subscribe((Subscriber<Void>) subscriber);
        } catch (RuntimeException | Error thrown) {
            // Reactor turns what a subscription throws into an error signal, but lets
            // JVM-fatal errors through: this exchange has to be answered all the same.
            if (subscriber == this) {
                fail(thrown);
            } else {
                end(thrown);
            }
        }
    }

    /**
     * {@link #write} what {@code response} builds once it is subscribed, from a
     * streaming thread. With Reactor's automatic context propagation the
     * thread-locals of this subscription are restored around it: a foreign
     * future is what Reactor does that for.
     */
    void writeFromStreamingThread(Supplier<Mono<Void>> response) {
        Mono<Void> built = Mono.defer(response);
        write(!propagates() ? built
                : Mono.fromFuture(CompletableFuture.completedFuture(built)).flatMap(restored -> {
                    subscribeHere(restored, this);
                    return Mono.never();
                }));
    }

    @Override
    public void onSubscribe(Subscription subscription) {
        if (Operators.replace(WRITE, this, subscription)) {
            subscription.request(Long.MAX_VALUE);
        }
    }

    @Override
    public void onNext(Void never) {}

    /** The response is written. */
    @Override
    public void onComplete() {
        if (!STATE.compareAndSet(this, RUNNING, DECIDED)) {
            return;
        }
        ReactiveStreamBody streamed = stream;
        // reactor-netty completes a running body write when its connection closes, and only
        // then cancels the exchange: the client of this stream left before its end.
        boolean left = streamed != null && streamed.abandoned()
                && ReactorNettyRequest.connectionClosed(exchange.getRequest());
        if (streamed != null) {
            streamed.written();
        }
        try {
            if (left) {
                px.completeCancelled(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST, out.panicked());
            } else {
                px.complete(out.status(), out.panicked());
            }
        } finally {
            end(null);
        }
    }

    @Override
    public void onError(Throwable failed) {
        fail(failed);
    }

    /**
     * The request failed with {@code failed}: stop what is still running for
     * it and answer the proxy error (or abort a committed response).
     */
    void fail(Throwable failed) {
        if (!STATE.compareAndSet(this, RUNNING, DECIDED)) {
            if (!cancelled()) {
                Operators.onErrorDropped(failed, currentContext());
            }
            return;
        }
        stopInputsAndStream();
        if (cancelled()) {
            // Nobody is there to answer, and the 499 is reported: a failure of what was stopped.
            return;
        }
        Mono<Void> answered;
        try {
            answered = handler.fail(out, px, failed);
        } catch (RuntimeException | Error unanswerable) {
            end(unanswerable);
            return;
        }
        subscribeWrite(answered, new ErrorWrite(this));
    }

    private void stopInputsAndStream() {
        ReactiveRequestBody reading = body;
        if (reading != null) {
            reading.cancel();
        }
        Input principals = resolving;
        if (principals != null) {
            principals.cancel();
        }
        Input checks = checking;
        if (checks != null) {
            checks.cancel();
        }
        ReactiveStreamBody streamed = stream;
        if (streamed != null) {
            streamed.ended();
        }
        if (webSocket != null) {
            webSocket.hangUp();
        }
    }

    /** Tell the subscriber, once. */
    private void end(Throwable failed) {
        if (state == ENDED) {
            return;
        }
        failure = failed;
        state = ENDED;
        if (failed != null) {
            actual.onError(failed);
        } else {
            actual.onComplete();
        }
    }

    /** Subscriber of the proxy error: apart from this call, whose own write may still signal. */
    private static final class ErrorWrite implements CoreSubscriber<Void> {
        private final ReactiveProxyCall call;

        ErrorWrite(ReactiveProxyCall call) {
            this.call = call;
        }

        @Override
        public Context currentContext() {
            return call.currentContext();
        }

        @Override
        public void onSubscribe(Subscription subscription) {
            if (Operators.replace(WRITE, call, subscription)) {
                subscription.request(Long.MAX_VALUE);
            }
        }

        @Override
        public void onNext(Void never) {}

        @Override
        public void onError(Throwable failed) {
            call.end(failed);
        }

        @Override
        public void onComplete() {
            call.end(null);
        }
    }

    /** No demand to track: there is never an element. */
    @Override
    public void request(long n) {}

    /**
     * The client went away: report it, then cancel what still runs — a write,
     * a native dispatch still pending in Rust, a body or principal still
     * awaited, a stream.
     */
    @Override
    public void cancel() {
        try {
            // Only a Rust answer that already arrived can teach its app tag (an answered
            // stream does); a request still queued, unread or pending in a buffered dispatch
            // cannot, so a name that is not allowlisted is tagged UNKNOWN.
            px.completeCancelled(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST, out.panicked());
        } finally {
            // First: whoever starts something from here on finds the call cancelled.
            Operators.terminate(WRITE, this);
            CompletableFuture<byte[]> dispatched = pending;
            if (dispatched != null) {
                dispatched.cancel(false);
            }
            stopInputsAndStream();
        }
    }
}
