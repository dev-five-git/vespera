package com.devfive.vespera.bridge;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.http.ResponseEntity;
import org.springframework.web.context.request.async.DeferredResult;
import org.springframework.mock.web.MockHttpServletResponse;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

/**
 * R66-J3-M1: an ASYNC request is admitted against the response executor's
 * capacity BEFORE the Rust handler runs, and an executor refusal after
 * admission never discards the executed response.
 */
class AsyncAdmissionTest {

    private static byte[] wire(String body) {
        byte[] h = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}"
                .getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + h.length + b.length).putInt(h.length).put(h).put(b).array();
    }

    private static ThreadPoolExecutor bounded(int threads, int queue) {
        return new ThreadPoolExecutor(threads, threads, 0L, TimeUnit.MILLISECONDS,
                new LinkedBlockingQueue<>(queue), new ThreadPoolExecutor.AbortPolicy());
    }

    /** A pool with no queue: its admission capacity is exactly {@code threads}. */
    private static ThreadPoolExecutor syncPool(int threads) {
        return new ThreadPoolExecutor(threads, threads, 0L, TimeUnit.MILLISECONDS,
                new java.util.concurrent.SynchronousQueue<>(), new ThreadPoolExecutor.AbortPolicy());
    }

    private static ProxyServletResponse proxied() {
        return new ProxyServletResponse(new MockHttpServletResponse(), "X-Request-Id", "rid-9");
    }

    private static ProxyExchange exchange() {
        return new ProxyExchange(LoggerFactory.getLogger(AsyncAdmissionTest.class),
                List.of(), "POST", "rid-9");
    }

    @Test
    void boundedPoolAdmitsUpToMaxThreadsPlusQueueThenRefuses() {
        AsyncAdmission admission = AsyncAdmission.of(bounded(2, 3));

        for (int i = 0; i < 5; i++) {
            assertTrue(admission.tryAcquire(), "permit " + i + " fits threads + queue");
        }
        assertFalse(admission.tryAcquire(), "a sixth dispatch is refused before Rust runs");
        admission.release();
        assertTrue(admission.tryAcquire(), "a released permit is admitted again");
    }

    @Test
    void nonPoolAndUnboundedExecutorsAdmitEverything() {
        AsyncAdmission inline = AsyncAdmission.of(Runnable::run);
        AsyncAdmission unbounded = AsyncAdmission.of(new ThreadPoolExecutor(1, 1, 0L,
                TimeUnit.MILLISECONDS, new LinkedBlockingQueue<>()));

        assertSameUnbounded(inline);
        assertSameUnbounded(unbounded);
        assertSameUnbounded(AsyncAdmission.UNBOUNDED);
    }

    private static void assertSameUnbounded(AsyncAdmission admission) {
        for (int i = 0; i < 10_000; i++) {
            assertTrue(admission.tryAcquire());
        }
        admission.release();
    }

    @Test
    void refusedAdmissionAnswers503WithoutDispatch() {
        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.refused(proxied(), exchange());

        ResponseEntity<?> entity = (ResponseEntity<?>) result.getResult();
        assertEquals(503, entity.getStatusCode().value());
        assertEquals("vespera: async response executor saturated",
                new String((byte[]) entity.getBody(), StandardCharsets.UTF_8));
    }

    @Test
    void executorRefusalAfterAdmissionBuildsTheExecutedResponseInline() {
        // Capacity 1: a leaked permit is visible as a refused tryAcquire().
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        java.util.concurrent.Executor refusing = task -> {
            throw new RejectedExecutionException("full");
        };
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, refusing, admission, proxied(), exchange(), "POST", Long.MAX_VALUE);
        assertFalse(admission.tryAcquire(), "the permit is held until the dispatch settles");
        nativeResult.complete(wire("created"));

        ResponseEntity<?> entity = (ResponseEntity<?>) result.getResult();
        assertEquals(200, entity.getStatusCode().value(),
                "the executed response is kept, not replaced by a 503");
        assertTrue(admission.tryAcquire(), "the admitted permit is released once settled");
    }

    /** R67-J1-M1: an Error from the executor builds the executed response and frees the permit. */
    @Test
    void executorErrorAfterAdmissionSettlesTheResultAndReleasesThePermit() {
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        java.util.concurrent.Executor oom = task -> {
            throw new OutOfMemoryError("unable to create native thread");
        };
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, oom, admission, proxied(), exchange(), "POST", Long.MAX_VALUE);
        nativeResult.complete(wire("created"));

        assertNotNull(result.getResult(), "the DeferredResult settles instead of hanging");
        assertEquals(200, ((ResponseEntity<?>) result.getResult()).getStatusCode().value(),
                "the executed response is built inline, not answered 500");
        assertTrue(admission.tryAcquire(), "the permit is released after the Error");
        assertFalse(admission.tryAcquire(), "and no second permit appeared");
    }

    /**
     * R67-J1-M1: a queued task whose submitting call then threw an Error is
     * claimed by the caller, so the build never runs a second time (no second
     * release of the permit).
     */
    @Test
    void queuedTaskAfterExecutorErrorDoesNotBuildOrReleaseTwice() {
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        AtomicReference<Runnable> queued = new AtomicReference<>();
        java.util.concurrent.Executor queueThenThrow = task -> {
            queued.set(task);
            throw new OutOfMemoryError("unable to create native thread");
        };
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, queueThenThrow, admission, proxied(), exchange(), "POST",
                Long.MAX_VALUE);
        nativeResult.complete(wire("created"));
        queued.get().run();

        assertEquals(200, ((ResponseEntity<?>) result.getResult()).getStatusCode().value(),
                "the executed response is built once, not answered 500");
        assertTrue(admission.tryAcquire());
        assertFalse(admission.tryAcquire(), "a double release would admit a second permit");
    }

    /**
     * R68-J1-L1: an inline executor runs the settle inside {@code execute}; an Error
     * thrown there (here by an observer, from which everything but an error of the JVM
     * is contained) must not escape, the settled answer stays, and the permit is
     * released once.
     */
    @Test
    void failureInSettleOnAnInlineExecutorIsContainedAndTheResultStaysSettled() {
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        DispatchObserver failing = event -> {
            throw new OutOfMemoryError("observer boom");
        };
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(AsyncAdmissionTest.class), List.of(failing), "POST", "rid-9");
        ListAppender<ILoggingEvent> log = captureAsyncErrors();
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, Runnable::run, admission, proxied(), exchange, "POST",
                Long.MAX_VALUE);
        List<ILoggingEvent> logged;
        try {
            nativeResult.complete(wire("created"));
            logged = errors(log);
        } finally {
            releaseAsyncErrors(log);
        }
        ILoggingEvent error = logged.stream().findFirst()
                .orElseThrow(() -> new AssertionError("the settle failure was dropped silently"));

        assertEquals("java.lang.OutOfMemoryError", error.getThrowableProxy().getClassName());
        assertEquals("rid-9", error.getMDCPropertyMap().get(VesperaProxyController.MDC_REQUEST_ID),
                "the ERROR carries the request id");
        assertEquals(200, ((ResponseEntity<?>) result.getResult()).getStatusCode().value());
        assertTrue(admission.tryAcquire(), "the permit is released once the settle failed");
        assertFalse(admission.tryAcquire(), "and no second permit appeared");
    }

    /**
     * R75-J2: a settle that throws before it completes the exchange still reports its
     * 500 exactly once (one DispatchEvent), and the admitted permit is released.
     */
    @Test
    void settleFailureBeforeTheExchangeCompletesIsReportedOnce() {
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        List<DispatchEvent> events = new java.util.ArrayList<>();
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(AsyncAdmissionTest.class), List.of(events::add), "POST",
                "rid-9");
        // getCause() throws while settle maps the failure, before settle completes the exchange.
        IllegalStateException unmappable = new IllegalStateException("boom") {
            @Override
            public synchronized Throwable getCause() {
                throw new AssertionError("cause boom");
            }
        };
        ListAppender<ILoggingEvent> log = captureAsyncErrors();
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, Runnable::run, admission, proxied(), exchange, "POST",
                Long.MAX_VALUE);
        try {
            nativeResult.completeExceptionally(unmappable);
        } finally {
            releaseAsyncErrors(log);
        }

        assertEquals(500, ((ResponseEntity<?>) result.getResult()).getStatusCode().value());
        assertEquals(1, events.size(), "the failed settle reports its 500 exactly once");
        assertEquals(500, events.get(0).status());
        assertTrue(admission.tryAcquire(), "the permit is released once the settle failed");
        assertFalse(admission.tryAcquire(), "and no second permit appeared");
    }

    /** The ERROR events logged by the async response builder while a test runs. */
    private static ListAppender<ILoggingEvent> captureAsyncErrors() {
        Logger logger = (Logger) LoggerFactory.getLogger(AsyncProxyResponses.class);
        ListAppender<ILoggingEvent> appender = new ListAppender<>();
        appender.start();
        logger.addAppender(appender);
        return appender;
    }

    private static void releaseAsyncErrors(ListAppender<ILoggingEvent> appender) {
        ((Logger) LoggerFactory.getLogger(AsyncProxyResponses.class)).detachAppender(appender);
    }

    private static List<ILoggingEvent> errors(ListAppender<ILoggingEvent> appender) {
        return appender.list.stream().filter(event -> event.getLevel() == Level.ERROR).toList();
    }

    /**
     * R68-J1-L1: an inline executor that runs the task and then throws keeps the
     * built response (never rebuilt) and reports the throw rather than dropping it.
     */
    @Test
    void inlineExecutorThrowingAfterRunningKeepsTheBuiltResponse() {
        AsyncAdmission admission = AsyncAdmission.of(syncPool(1));
        assertTrue(admission.tryAcquire());
        java.util.concurrent.Executor runsThenThrows = task -> {
            task.run();
            throw new IllegalStateException("thrown after the task ran");
        };
        ListAppender<ILoggingEvent> log = captureAsyncErrors();
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, runsThenThrows, admission, proxied(), exchange(), "POST",
                Long.MAX_VALUE);
        List<ILoggingEvent> logged;
        try {
            nativeResult.complete(wire("created"));
            logged = errors(log);
        } finally {
            releaseAsyncErrors(log);
        }

        assertEquals(1, logged.size(), "the throw is reported once");
        assertEquals("java.lang.IllegalStateException",
                logged.get(0).getThrowableProxy().getClassName());
        assertEquals(200, ((ResponseEntity<?>) result.getResult()).getStatusCode().value());
        assertTrue(admission.tryAcquire(), "the permit is released exactly once");
        assertFalse(admission.tryAcquire(), "and no second permit appeared");
    }

    /** R67-J1-M1: a build that throws an Error still reports exactly one failure. */
    @Test
    void buildErrorIsReportedAsTheFailure() {
        AtomicReference<Throwable> failure = new AtomicReference<>();
        AtomicInteger calls = new AtomicInteger();

        AsyncProxyResponses.buildThenDone(() -> {
            throw new AssertionError("boom");
        }, (built, cause) -> {
            calls.incrementAndGet();
            failure.set(cause);
        });

        assertEquals(1, calls.get());
        assertTrue(failure.get() instanceof AssertionError);
    }
}
