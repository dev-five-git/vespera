package com.devfive.vespera.bridge;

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

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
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
        AsyncAdmission admission = AsyncAdmission.of(bounded(1, 1));
        assertTrue(admission.tryAcquire());
        java.util.concurrent.Executor refusing = task -> {
            throw new RejectedExecutionException("full");
        };
        CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();

        DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                nativeResult, refusing, admission, proxied(), exchange(), "POST", Long.MAX_VALUE);
        nativeResult.complete(wire("created"));

        ResponseEntity<?> entity = (ResponseEntity<?>) result.getResult();
        assertEquals(200, entity.getStatusCode().value(),
                "the executed response is kept, not replaced by a 503");
        assertTrue(admission.tryAcquire(), "the admitted permit is released once settled");
    }
}
