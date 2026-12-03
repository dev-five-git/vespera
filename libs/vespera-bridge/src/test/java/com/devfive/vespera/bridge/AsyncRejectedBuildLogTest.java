package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import jakarta.servlet.AsyncEvent;
import jakarta.servlet.AsyncListener;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.RejectedExecutionException;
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
 * An executor that refuses the build after the request has already ended (the
 * end claimed the build and returned the permit) must not be logged as an error:
 * the executor never accepted the build, and the end already settled its bookkeeping.
 */
class AsyncRejectedBuildLogTest {

    private static byte[] wire(String body) {
        byte[] h = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}"
                .getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + h.length + b.length).putInt(h.length).put(h).put(b).array();
    }

    /**
     * Its {@code execute} ends the servlet request first (as a container that gives up on
     * the request mid-submit would) and then refuses the task.
     */
    private static final class EndingRejectingPool extends ThreadPoolExecutor {
        private Runnable beforeRefusing = () -> { };

        EndingRejectingPool() {
            super(1, 1, 0L, TimeUnit.MILLISECONDS, new LinkedBlockingQueue<>(1));
        }

        @Override
        public void execute(Runnable task) {
            beforeRefusing.run();
            throw new RejectedExecutionException("refused after the request ended");
        }
    }

    @Test
    void aRefusedBuildForAnEndedRequestIsNotLoggedAsAnError() throws Exception {
        Logger logger = (Logger) LoggerFactory.getLogger(AsyncProxyResponses.class);
        ListAppender<ILoggingEvent> appender = new ListAppender<>();
        appender.start();
        logger.addAppender(appender);
        EndingRejectingPool pool = new EndingRejectingPool();
        try {
            AsyncAdmission admission = AsyncAdmission.of(pool);
            assertTrue(admission.tryAcquire(), "this dispatch's permit");

            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/refused");
            request.setAsyncSupported(true);
            MockHttpServletResponse servletResponse = new MockHttpServletResponse();
            ProxyServletResponse response =
                    new ProxyServletResponse(servletResponse, "X-Request-Id", "rid-12");
            ProxyExchange exchange = new ProxyExchange(
                    LoggerFactory.getLogger(AsyncRejectedBuildLogTest.class), List.of(), "GET",
                    "rid-12");
            CompletableFuture<byte[]> nativeResult = new CompletableFuture<>();
            DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                    nativeResult, pool, admission, response, exchange, "GET", Long.MAX_VALUE);
            WebAsyncManager manager = WebAsyncUtils.getAsyncManager(request);
            manager.setAsyncWebRequest(new StandardServletAsyncWebRequest(request, servletResponse));
            manager.startDeferredResultProcessing(result);
            MockAsyncContext context = (MockAsyncContext) request.getAsyncContext();
            pool.beforeRefusing = () -> {
                for (AsyncListener listener : context.getListeners()) {
                    try {
                        listener.onError(new AsyncEvent(context, new IOException("Broken pipe")));
                    } catch (IOException failure) {
                        throw new IllegalStateException(failure);
                    }
                }
            };

            nativeResult.complete(wire("refused"));

            List<ILoggingEvent> errors = appender.list.stream()
                    .filter(event -> event.getLevel() == Level.ERROR).toList();
            assertTrue(errors.isEmpty(), "no ERROR for a build refused after the request ended");
            assertTrue(admission.tryAcquire(), "the ended request returned the dispatch's permit");
            assertTrue(admission.tryAcquire(), "the second permit (capacity is 2)");
            assertFalse(admission.tryAcquire(), "the permit was returned exactly once");
        } finally {
            logger.detachAppender(appender);
            pool.shutdownNow();
        }
    }
}
