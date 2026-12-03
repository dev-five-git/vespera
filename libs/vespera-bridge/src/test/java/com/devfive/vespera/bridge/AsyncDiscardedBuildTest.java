package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.AsyncEvent;
import jakarta.servlet.AsyncListener;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.http.ResponseEntity;
import org.springframework.mock.web.MockAsyncContext;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.web.context.request.async.DeferredResult;
import org.springframework.web.context.request.async.StandardServletAsyncWebRequest;
import org.springframework.web.context.request.async.WebAsyncManager;
import org.springframework.web.context.request.async.WebAsyncUtils;

/**
 * An executor that drops a completion ({@link ThreadPoolExecutor.DiscardPolicy})
 * never runs the build, so the request's end is the only thing that can return
 * its admitted permit: it must, or every later ASYNC request is refused.
 */
class AsyncDiscardedBuildTest {

    private static byte[] wire(String body) {
        byte[] h = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}"
                .getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + h.length + b.length).putInt(h.length).put(h).put(b).array();
    }

    private static ProxyServletResponse proxied() {
        return new ProxyServletResponse(new MockHttpServletResponse(), "X-Request-Id", "rid-11");
    }

    private static ProxyExchange exchange() {
        return new ProxyExchange(LoggerFactory.getLogger(AsyncDiscardedBuildTest.class),
                List.of(), "GET", "rid-11");
    }

    @Test
    void aRequestEndingAfterADiscardedBuildReturnsItsPermit() throws Exception {
        CountDownLatch hold = new CountDownLatch(1);
        ThreadPoolExecutor pool = new ThreadPoolExecutor(1, 1, 0L, TimeUnit.MILLISECONDS,
                new LinkedBlockingQueue<>(1), new ThreadPoolExecutor.DiscardPolicy());
        try {
            // One thread busy, one queue slot taken: the next completion is discarded.
            pool.execute(() -> awaitQuietly(hold));
            pool.execute(() -> { });
            AsyncAdmission admission = AsyncAdmission.of(pool);
            assertTrue(admission.tryAcquire(), "this dispatch's permit");
            assertTrue(admission.tryAcquire(), "the second permit (capacity is 2)");
            assertFalse(admission.tryAcquire(), "the executor is full");

            CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();
            DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                    nativeResult, pool, admission, proxied(), exchange(), "GET", Long.MAX_VALUE);
            nativeResult.complete(wire("late"));
            assertFalse(result.hasResult(), "the discarded build never answers");
            assertFalse(admission.tryAcquire(), "the dispatch still holds its permit");

            // The container ends the request (here: the client went away).
            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/discarded");
            request.setAsyncSupported(true);
            WebAsyncManager manager = WebAsyncUtils.getAsyncManager(request);
            manager.setAsyncWebRequest(new StandardServletAsyncWebRequest(
                    request, new MockHttpServletResponse()));
            manager.startDeferredResultProcessing(result);
            MockAsyncContext context = (MockAsyncContext) request.getAsyncContext();
            for (AsyncListener listener : context.getListeners()) {
                listener.onError(new AsyncEvent(context, new IOException("Broken pipe")));
            }

            assertTrue(admission.tryAcquire(), "ending the request returned the discarded dispatch's permit");
        } finally {
            hold.countDown();
            pool.shutdownNow();
        }
    }

    private static void awaitQuietly(CountDownLatch latch) {
        try {
            latch.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }
}
