package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.netty.buffer.ByteBuf;
import io.netty.buffer.UnpooledByteBufAllocator;
import java.io.IOException;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import org.springframework.http.HttpMethod;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.CoreSubscriber;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * One proxied exchange as a state machine: its body, its principal and its
 * native dispatch signal in any order, any of them may fail, and the client
 * may leave after any of those signals. Whatever happens, the request reaches
 * Rust at most once and never after the client left, the observers hear of it
 * exactly once, the subscriber gets one terminal signal (none once it
 * cancelled) and every body buffer is released exactly once.
 */
class ReactiveProxyCallTest {

    private static final NettyDataBufferFactory FACTORY =
            new NettyDataBufferFactory(UnpooledByteBufAllocator.DEFAULT);

    /** Signals what the test tells it to, also to a subscriber that cancelled (publishers may). */
    private static final class Body extends Flux<DataBuffer> implements Subscription {
        final List<ByteBuf> sent = new ArrayList<>();
        CoreSubscriber<? super DataBuffer> to;
        boolean cancelled;

        @Override
        public void subscribe(CoreSubscriber<? super DataBuffer> actual) {
            assertNull(to, "the body is subscribed once");
            to = actual;
            actual.onSubscribe(this);
        }

        void next(String text) {
            ByteBuf buffer = UnpooledByteBufAllocator.DEFAULT.heapBuffer(16);
            buffer.writeCharSequence(text, java.nio.charset.StandardCharsets.US_ASCII);
            sent.add(buffer);
            if (to != null) {
                to.onNext(FACTORY.wrap(buffer));
            } else {
                buffer.release();
            }
        }

        @Override
        public void request(long n) {}

        @Override
        public void cancel() {
            cancelled = true;
        }
    }

    private static final class Principal extends Mono<VesperaPrincipal> implements Subscription {
        CoreSubscriber<? super VesperaPrincipal> to;
        boolean cancelled;

        @Override
        public void subscribe(CoreSubscriber<? super VesperaPrincipal> actual) {
            to = actual;
            actual.onSubscribe(this);
        }

        @Override
        public void request(long n) {}

        @Override
        public void cancel() {
            cancelled = true;
        }
    }

    /** What the server subscribes the exchange with. */
    private static final class Server implements CoreSubscriber<Void> {
        Subscription subscription;
        int completions;
        final List<Throwable> errors = new ArrayList<>();

        @Override
        public void onSubscribe(Subscription s) {
            subscription = s;
            s.request(Long.MAX_VALUE);
        }

        @Override
        public void onNext(Void never) {
            throw new AssertionError();
        }

        @Override
        public void onError(Throwable failure) {
            errors.add(failure);
        }

        @Override
        public void onComplete() {
            completions++;
        }

        int terminals() {
            return completions + errors.size();
        }
    }

    /** The native dispatch: a pending future per request. */
    private static final class Rust implements VesperaReactiveProxyHandler.Transport {
        final List<byte[]> requests = new CopyOnWriteArrayList<>();
        final List<CompletableFuture<byte[]>> answers = new CopyOnWriteArrayList<>();
        /** Answers before the dispatch returns. */
        boolean ready;
        Throwable refused;

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            requests.add(wireRequest);
            if (refused instanceof RuntimeException thrown) {
                throw thrown;
            }
            CompletableFuture<byte[]> answer = ready ? CompletableFuture.completedFuture(OK) : new CompletableFuture<>();
            answers.add(answer);
            return answer;
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body) {
            throw new AssertionError("the buffered path only");
        }
    }

    private static final byte[] OK = responseWire(200, "{\"content-type\":\"application/json\"}", "{}");
    private static final VesperaPrincipal ALICE = VesperaPrincipal.of("alice", "ADMIN");

    private static VesperaReactiveProxyHandler handler(Rust rust, ReactivePrincipalResolver principals,
            List<DispatchObserver> observers) {
        return new VesperaReactiveProxyHandler(new ReactiveHeaderAppNameResolver("X-Vespera-App"), principals,
                1 << 20, 1 << 20, null, observers, CorsHandling.RUST, rust, Schedulers.immediate(),
                new VesperaStreamingExecutor(1, 0));
    }

    private static MockServerWebExchange exchange(HttpMethod method, Flux<DataBuffer> body, Integer length) {
        MockServerHttpRequest.BodyBuilder request =
                MockServerHttpRequest.method(method, "/a").header("Accept", "application/json");
        if (length != null) {
            request.header("Content-Length", length.toString());
        }
        return MockServerWebExchange.from(body == null ? request.build() : request.body(body));
    }

    /** One generated exchange, its signals in one order, the client leaving after {@code cancelAfter} of them. */
    private static final class Run {
        final Rust rust = new Rust();
        final Body body = new Body();
        final Principal principal = new Principal();
        final Server server = new Server();
        final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
        boolean cancelled;
        boolean racing;
        String expectedBody = "";

        void check(String what, boolean dispatchExpected, Integer statusExpected) {
            assertEquals(dispatchExpected ? 1 : 0, rust.requests.size(), what + ": dispatches");
            assertEquals(statusExpected == null ? List.of() : List.of(statusExpected),
                    events.stream().map(DispatchEvent::status).toList(), what + ": observed");
            if (racing && cancelled) {
                // A completion already on its way when the cancel came may still arrive.
                assertTrue(server.terminals() <= 1, what + ": terminal signals");
            } else {
                assertEquals(statusExpected != null && !cancelled ? 1 : 0, server.terminals(),
                        what + ": terminal signals");
            }
            for (ByteBuf sent : body.sent) {
                assertEquals(0, sent.refCnt(), what + ": body buffer");
            }
            if (dispatchExpected) {
                byte[] wire = rust.requests.get(0);
                int header = java.nio.ByteBuffer.wrap(wire).getInt();
                assertEquals(expectedBody, new String(wire, 4 + header, wire.length - 4 - header), what);
                assertEquals(principalForwarded, ReactiveTestSupport.header(wire).path("principal").path("name")
                        .asText(null), what + ": principal");
            }
        }

        String principalForwarded;
    }

    /**
     * The model: signals are fed one by one; the request is dispatched when the
     * last input arrived, answered when the native future ends, refused when an
     * input fails; nothing changes any more once it ended or was cancelled.
     */
    @Test
    void anyOrderOfSignalsAndACancelAfterAnyOfThemEndsTheExchangeOnce() {
        Random random = new Random(20261224);
        int dispatchedThenCancelled = 0;
        int cancelledBeforeDispatch = 0;
        int failedInputs = 0;
        for (int round = 0; round < 4_000; round++) {
            Run run = new Run();
            // What each source will signal, in its order.
            List<String> bodySignals = new ArrayList<>();
            StringBuilder text = new StringBuilder();
            for (int i = random.nextInt(4); i > 0; i--) {
                bodySignals.add("next:" + "abc".substring(0, random.nextInt(4)));
                text.append(bodySignals.get(bodySignals.size() - 1).substring(5));
            }
            bodySignals.add(random.nextInt(6) == 0 ? "bodyError" : "bodyEnd");
            boolean principals = random.nextBoolean();
            List<String> principalSignals = new ArrayList<>();
            if (principals) {
                principalSignals.add(List.of("alice", "alice", "nobody", "principalError").get(random.nextInt(4)));
            }
            List<String> signals = new ArrayList<>();
            while (!bodySignals.isEmpty() || !principalSignals.isEmpty()) {
                List<String> from = bodySignals.isEmpty() ? principalSignals
                        : principalSignals.isEmpty() || random.nextInt(3) > 0 ? bodySignals : principalSignals;
                signals.add(from.remove(0));
            }
            signals.add(random.nextInt(5) == 0 ? "rustFails" : "rustAnswers");
            run.rust.ready = random.nextInt(4) == 0;
            int cancelAfter = random.nextInt(3) == 0 ? Integer.MAX_VALUE : random.nextInt(signals.size() + 1);
            String what = "round " + round + " " + signals + " ready=" + run.rust.ready + " cancel after " + cancelAfter;

            // Without a declared length, "short" bodies do not exist: any body is complete.
            VesperaReactiveProxyHandler handler = handler(run.rust,
                    principals ? exchange -> run.principal : null, List.of(run.events::add));
            handler.handle(exchange(HttpMethod.POST, run.body, null)).subscribe(run.server);

            int missing = principals ? 2 : 1;
            Integer status = null;
            boolean dispatched = false;
            run.expectedBody = text.toString();
            for (int i = 0; i <= signals.size(); i++) {
                if (i == cancelAfter) {
                    run.server.subscription.cancel();
                    run.cancelled = status == null;
                    if (status == null) {
                        status = VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST;
                        if (dispatched) {
                            dispatchedThenCancelled++;
                            assertTrue(run.rust.answers.get(0).isCancelled(), what + ": the native handler is aborted");
                        } else {
                            cancelledBeforeDispatch++;
                        }
                    }
                }
                if (i == signals.size()) {
                    break;
                }
                String signal = signals.get(i);
                boolean open = status == null;
                switch (signal) {
                    case "bodyEnd" -> {
                        run.body.to.onComplete();
                        missing--;
                    }
                    case "bodyError" -> {
                        run.body.to.onError(new IOException("reset"));
                        if (open) {
                            status = 500;
                            failedInputs++;
                        }
                    }
                    case "alice", "nobody" -> {
                        if (signal.equals("alice")) {
                            run.principal.to.onNext(ALICE);
                            run.principalForwarded = "alice";
                        }
                        run.principal.to.onComplete();
                        missing--;
                    }
                    case "principalError" -> {
                        run.principal.to.onError(new IllegalStateException("no session store"));
                        if (open) {
                            status = 500;
                            failedInputs++;
                        }
                    }
                    case "rustAnswers", "rustFails" -> {
                        if (dispatched && !run.rust.ready) {
                            boolean answers = signal.equals("rustAnswers");
                            if (answers) {
                                run.rust.answers.get(0).complete(OK);
                            } else {
                                run.rust.answers.get(0).completeExceptionally(new IllegalStateException("lost"));
                            }
                            if (open) {
                                status = answers ? 200 : 500;
                            }
                        }
                    }
                    default -> run.body.next(signal.substring(5));
                }
                if (status == null && missing == 0 && !dispatched) {
                    dispatched = true;
                    if (run.rust.ready) {
                        status = 200;
                    }
                }
                assertEquals(dispatched ? 1 : 0, run.rust.requests.size(), what + " at " + signal);
            }
            run.check(what, dispatched, status);
            // A cancel after the end, or a second one, changes nothing.
            run.server.subscription.cancel();
            run.check(what + ", cancelled again", dispatched, status);
        }
        assertTrue(dispatchedThenCancelled > 100, "" + dispatchedThenCancelled);
        assertTrue(cancelledBeforeDispatch > 300, "" + cancelledBeforeDispatch);
        assertTrue(failedInputs > 300, "" + failedInputs);
    }

    /** Runs both at the same moment; {@code here} is held back by {@code lag} ns ({@code < 0}: the other one). */
    private static void race(ExecutorService other, int lag, Runnable here, Runnable there) throws Exception {
        AtomicInteger ready = new AtomicInteger();
        Future<?> second = other.submit(() -> {
            ready.incrementAndGet();
            spinUntil(ready, Math.max(0, -lag));
            there.run();
        });
        ready.incrementAndGet();
        spinUntil(ready, Math.max(0, lag));
        here.run();
        second.get(10, TimeUnit.SECONDS);
    }

    /** By the clock: {@code onSpinWait} is nothing at all on JDK 17 for ARM, and a loop of it is compiled away. */
    private static void spinUntil(AtomicInteger ready, int nanos) {
        while (ready.get() < 2) {
            Thread.onSpinWait();
        }
        long start = System.nanoTime();
        while (System.nanoTime() - start < nanos) {
            Thread.onSpinWait();
        }
    }

    /**
     * The signals come from different threads (the body from the event loop, the
     * principal from a session store, the answer from a Tokio worker, the cancel
     * from the event loop): the last input dispatches the request, once; a
     * client that leaves meets an exchange that is either answered or not.
     */
    @Test
    void signalsThatRaceEndTheExchangeOnce() throws Exception {
        Random random = new Random(20261224);
        ExecutorService other = Executors.newSingleThreadExecutor();
        int answered = 0;
        int dispatchedToo = 0;
        // The lag of the cancel in ns, moved after each round towards the moment at which either may win.
        int lagToAnswer = 0;
        int lagToDispatch = 0;
        try {
            for (int round = 0; round < 6_000; round++) {
                Run run = new Run();
                run.racing = true;
                run.expectedBody = "ab";
                run.principalForwarded = "alice";
                handler(run.rust, exchange -> run.principal, List.of(run.events::add))
                        .handle(exchange(HttpMethod.POST, run.body, null)).subscribe(run.server);
                run.body.next("ab");
                Runnable bodyEnds = run.body.to::onComplete;
                Runnable principalArrives = () -> {
                    run.principal.to.onNext(ALICE);
                    run.principal.to.onComplete();
                };
                Runnable leaves = run.server.subscription::cancel;
                String what = "round " + round;
                int jitter = random.nextInt(4_000) - 2_000;
                if (round % 2 == 0) {
                    race(other, jitter, bodyEnds, principalArrives);
                    assertEquals(1, run.rust.requests.size(), what);
                    race(other, lagToAnswer + jitter, leaves, () -> run.rust.answers.get(0).complete(OK));
                } else {
                    principalArrives.run();
                    race(other, lagToDispatch + jitter, leaves, bodyEnds);
                }
                assertEquals(1, run.events.size(), what);
                int status = run.events.get(0).status();
                run.cancelled = status != 200;
                run.check(what, !run.rust.requests.isEmpty(), status);
                if (round % 2 == 0) {
                    answered += run.cancelled ? 0 : 1;
                    lagToAnswer += run.cancelled ? 500 : -500;
                } else {
                    dispatchedToo += run.rust.requests.size();
                    lagToDispatch += run.rust.requests.isEmpty() ? 500 : -500;
                }
                if (run.cancelled && !run.rust.answers.isEmpty()) {
                    assertTrue(run.rust.answers.get(0).isDone(), what + ": answered or aborted, not left running");
                }
            }
        } finally {
            other.shutdownNow();
        }
        assertTrue(answered > 300 && answered < 2_700, "answered before the cancel: " + answered);
        assertTrue(dispatchedToo > 300 && dispatchedToo < 2_700, "dispatched before the cancel: " + dispatchedToo);
    }

    /** {@code retry()}, a filter that subscribes twice: the request is not sent to Rust again. */
    @Test
    void aSecondSubscriptionNeverDispatchesAgain() {
        Rust rust = new Rust();
        Mono<Void> exchange = handler(rust, null, List.of()).handle(exchange(HttpMethod.GET, null, 0));
        Server first = new Server();
        exchange.subscribe(first);
        assertEquals(1, rust.requests.size());
        Server early = new Server();
        exchange.subscribe(early);
        assertTrue(early.errors.get(0) instanceof IllegalStateException, "while the first still runs: an error");
        rust.answers.get(0).complete(OK);
        assertEquals(1, first.completions);
        Server late = new Server();
        exchange.subscribe(late);
        assertEquals(1, late.completions, "the outcome of the first");
        assertEquals(1, rust.requests.size());
        assertEquals(1, early.terminals());
    }

    @Test
    void theOutcomeOfAFailedExchangeIsReplayedToo() {
        Rust rust = new Rust();
        MockServerWebExchange exchange = exchange(HttpMethod.GET, null, 0);
        // Committed before the proxy answers: the failure can only abort the connection.
        exchange.getResponse().setComplete().block();
        rust.refused = new IllegalStateException("closing");
        Mono<Void> call = handler(rust, null, List.of()).handle(exchange);
        Server first = new Server();
        call.subscribe(first);
        assertEquals(List.of(rust.refused), first.errors);
        Server late = new Server();
        call.subscribe(late);
        assertEquals(List.of(rust.refused), late.errors);
        assertEquals(1, rust.requests.size());
    }

    /** The resolver's answers that need no subscription: known, none, failed, thrown. */
    @Test
    void aPrincipalKnownAtOnceIsForwardedOrRefusesTheRequest() {
        record Case(ReactivePrincipalResolver resolver, String forwarded, int status) {}
        IllegalStateException broken = new IllegalStateException("no session store");
        List<Case> cases = List.of(
                new Case(exchange -> Mono.just(ALICE), "alice", 200),
                new Case(exchange -> Mono.empty(), null, 200),
                new Case(exchange -> null, null, 200),
                new Case(exchange -> Mono.fromSupplier(() -> ALICE), "alice", 200),
                new Case(exchange -> Mono.error(broken), null, 500),
                new Case(exchange -> Mono.error(new IOException("checked")), null, 500),
                new Case(exchange -> {
                    throw broken;
                }, null, 500),
                new Case(exchange -> Mono.error(
                        new org.springframework.web.server.ResponseStatusException(
                                org.springframework.http.HttpStatus.UNAUTHORIZED, "sign in")), null, 401));
        for (Case each : cases) {
            Rust rust = new Rust();
            rust.ready = true;
            List<DispatchEvent> events = new ArrayList<>();
            MockServerWebExchange exchange = exchange(HttpMethod.GET, null, 0);
            Server server = new Server();
            handler(rust, each.resolver, List.of(events::add)).handle(exchange).subscribe(server);
            assertEquals(1, server.completions);
            assertEquals(each.status, exchange.getResponse().getStatusCode().value());
            assertEquals(List.of(each.status), events.stream().map(DispatchEvent::status).toList());
            assertEquals(each.status == 200 ? 1 : 0, rust.requests.size());
            if (each.status == 200) {
                assertEquals(each.forwarded, ReactiveTestSupport.header(rust.requests.get(0)).path("principal")
                        .path("name").asText(null));
            }
        }
    }

    /**
     * What reads the subscriber's context (Spring Security, tracing) finds it in
     * the request body, the principal and the commit of the response, whether
     * Rust answers, fails, or streams.
     */
    @Test
    void theBodyThePrincipalAndTheWriteSeeTheSubscribersContext() {
        for (boolean answers : new boolean[] {true, false}) {
            List<String> seen = new ArrayList<>();
            Rust rust = new Rust();
            MockServerWebExchange exchange = exchange(HttpMethod.POST,
                    Flux.<DataBuffer>deferContextual(context -> {
                        seen.add("body " + context.get("who"));
                        return Flux.empty();
                    }), null);
            exchange.getResponse().beforeCommit(() -> Mono.<Void>deferContextual(context -> {
                seen.add("write " + context.get("who"));
                return Mono.empty();
            }));
            Server server = new Server();
            handler(rust, ignored -> Mono.deferContextual(context -> {
                seen.add("principal " + context.get("who"));
                return Mono.just(ALICE);
            }), List.of()).handle(exchange).contextWrite(context -> context.put("who", "alice")).subscribe(server);
            if (answers) {
                rust.answers.get(0).complete(OK);
            } else {
                rust.answers.get(0).completeExceptionally(new IllegalStateException("lost"));
            }
            assertEquals(1, server.completions);
            assertEquals(answers ? 200 : 500, exchange.getResponse().getStatusCode().value());
            assertEquals(List.of("body alice", "principal alice", "write alice"), seen);
        }
        List<String> seen = new java.util.concurrent.CopyOnWriteArrayList<>();
        ReactiveStreamFixture served = ReactiveStreamFixture.explicit();
        served.response.beforeCommit(() -> Mono.<Void>deferContextual(context -> {
            seen.add("stream " + context.get("who"));
            return Mono.empty();
        }));
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            served.handler(streaming, (header, body) -> {
                header.accept(ReactiveStreamFixture.header(200, "{\"content-type\":\"text/event-stream\"}"));
                body.write('a');
                body.flush();
            }).handle(served.exchange()).contextWrite(context -> context.put("who", "alice"))
                    .block(java.time.Duration.ofSeconds(10));
        }
        assertEquals("a", served.response.body());
        assertEquals(List.of("stream alice"), seen);
    }

    /** What is wrong with an observer is no business of the client, a missing class or a checked exception neither. */
    @Test
    void whateverAnObserverThrowsNeverReachesTheClient() {
        for (Throwable thrown : List.of(new IllegalStateException("bug"), new IOException("audit log full"),
                new NoClassDefFoundError("com/example/Audit"))) {
            Rust rust = new Rust();
            Server server = new Server();
            List<DispatchEvent> events = new ArrayList<>();
            MockServerWebExchange exchange = exchange(HttpMethod.GET, null, 0);
            handler(rust, null, List.of(event -> ReactiveProxyCallTest.<RuntimeException>sneak(thrown), events::add))
                    .handle(exchange).subscribe(server);
            rust.answers.get(0).complete(OK);
            assertEquals(List.of(), server.errors, thrown.toString());
            assertEquals(1, server.completions);
            assertEquals(200, exchange.getResponse().getStatusCode().value());
            assertEquals(1, events.size(), "and the other observers are still told");
        }
    }

    @SuppressWarnings("unchecked")
    private static <T extends Throwable> void sneak(Throwable thrown) throws T {
        throw (T) thrown;
    }

    /** An observer that dies with the JVM must not leave the exchange (and its connection) open. */
    @Test
    void anObserverThatThrowsAnErrorStillEndsTheExchange() {
        OutOfMemoryError dying = new OutOfMemoryError("observer");
        Rust rust = new Rust();
        AtomicInteger calls = new AtomicInteger();
        Server server = new Server();
        Throwable thrown = null;
        try {
            handler(rust, null, List.of(event -> {
                calls.incrementAndGet();
                throw dying;
            })).handle(exchange(HttpMethod.GET, null, 0)).subscribe(server);
            rust.answers.get(0).complete(OK);
        } catch (OutOfMemoryError propagated) {
            thrown = propagated;
        }
        assertEquals(1, server.terminals(), "the server is told");
        assertEquals(1, calls.get());
        assertTrue(thrown == null || thrown == dying);
    }

    /** The write belongs to the request: a client that leaves while it runs cancels it, once. */
    @Test
    void aCancelDuringTheResponseWriteCancelsTheWrite() {
        Rust rust = new Rust();
        rust.ready = true;
        AtomicInteger cancels = new AtomicInteger();
        MockServerWebExchange exchange = exchange(HttpMethod.GET, null, 0);
        exchange.getResponse().setWriteHandler(body -> Mono.<Void>never().doOnCancel(cancels::incrementAndGet));
        List<DispatchEvent> events = new ArrayList<>();
        Server server = new Server();
        handler(rust, null, List.of(events::add)).handle(exchange).subscribe(server);
        assertEquals(0, server.terminals());
        assertEquals(List.of(), events);
        server.subscription.cancel();
        assertEquals(1, cancels.get());
        assertEquals(0, server.terminals());
        assertEquals(List.of(499), events.stream().map(DispatchEvent::status).toList());
        server.subscription.cancel();
        assertEquals(1, cancels.get());
        assertEquals(1, events.size());
    }

    /** A write that fails after the response was committed aborts the connection with its own error. */
    @Test
    void aFailedWriteReachesTheServerOnce() {
        Rust rust = new Rust();
        rust.ready = true;
        IOException reset = new IOException("Connection reset by peer");
        ServerWebExchange exchange = exchange(HttpMethod.GET, null, 0);
        ((MockServerWebExchange) exchange).getResponse().setWriteHandler(body -> Mono.error(reset));
        List<DispatchEvent> events = new ArrayList<>();
        Server server = new Server();
        handler(rust, null, List.of(events::add)).handle(exchange).subscribe(server);
        assertEquals(1, server.errors.size());
        assertSame(reset, server.errors.get(0));
        assertEquals(1, events.size());
        assertFalse(rust.requests.isEmpty());
    }
}
