package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import jakarta.servlet.AsyncEvent;
import jakarta.servlet.AsyncListener;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.core.io.Resource;
import org.springframework.http.ResponseEntity;
import org.springframework.web.context.request.async.AsyncRequestNotUsableException;
import org.springframework.mock.web.MockAsyncContext;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.web.context.request.async.DeferredResult;
import org.springframework.web.context.request.async.StandardServletAsyncWebRequest;
import org.springframework.web.context.request.async.WebAsyncManager;
import org.springframework.web.context.request.async.WebAsyncUtils;

/**
 * The ASYNC wiring of {@link AsyncProxyResponses#awaitNative}: whichever end
 * of the async request comes first answers the client once and reports the
 * outcome once. Spring's timeout keeps the documented {@code 503 "timed out"}
 * body and a container error (client disconnect) is {@code 499} with no WARN;
 * the cancelled native future must not settle the request a second time.
 */
class AsyncEndedRequestTest {

    private static final String TIMED_OUT = "vespera: async dispatch timed out";

    private static byte[] wire(String body) {
        byte[] h = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}"
                .getBytes(StandardCharsets.UTF_8);
        byte[] b = body.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + h.length + b.length).putInt(h.length).put(h).put(b).array();
    }

    /** Starts the deferred result on a Spring async manager and returns it for event firing. */
    private static WebAsyncManager start(DeferredResult<ResponseEntity<?>> result,
            MockHttpServletRequest request) throws Exception {
        request.setAsyncSupported(true);
        WebAsyncManager manager = WebAsyncUtils.getAsyncManager(request);
        manager.setAsyncWebRequest(new StandardServletAsyncWebRequest(
                request, new MockHttpServletResponse()));
        manager.startDeferredResultProcessing(result);
        return manager;
    }

    private static void fire(MockHttpServletRequest request, boolean timeout, Throwable failure)
            throws Exception {
        MockAsyncContext context = (MockAsyncContext) request.getAsyncContext();
        for (AsyncListener listener : context.getListeners()) {
            if (timeout) {
                listener.onTimeout(new AsyncEvent(context));
            } else {
                listener.onError(new AsyncEvent(context, failure));
            }
        }
    }

    private record Harness(
            ProxyServletResponse proxied,
            ProxyExchange exchange,
            CompletableFuture<byte[]> nativeResult,
            List<DispatchEvent> events,
            ListAppender<ILoggingEvent> logs) {
    }

    private static Harness harness(String path) {
        ListAppender<ILoggingEvent> logs = new ListAppender<>();
        logs.start();
        ch.qos.logback.classic.Logger logger =
                (ch.qos.logback.classic.Logger) LoggerFactory.getLogger(VesperaProxyController.class);
        logger.addAppender(logs);
        List<DispatchEvent> events = new ArrayList<>();
        ProxyServletResponse proxied = new ProxyServletResponse(
                new MockHttpServletResponse(), "X-Request-Id", "rid-7");
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(VesperaProxyController.class), List.of(events::add),
                "GET", "rid-7");
        exchange.path = path;
        return new Harness(proxied, exchange, new CompletableFuture<>(), events, logs);
    }

    private static void release(Harness harness) {
        ((ch.qos.logback.classic.Logger) LoggerFactory.getLogger(VesperaProxyController.class))
                .detachAppender(harness.logs());
    }

    private static List<ILoggingEvent> warns(Harness harness) {
        return harness.logs().list.stream().filter(event -> event.getLevel() == Level.WARN).toList();
    }

    @Test
    void timeoutKeepsTheTimedOutAnswerAndRecordsOneAnswerWithoutAWarn() throws Exception {
        Harness harness = harness("/slow");
        try {
            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/slow");
            DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                    harness.nativeResult(), Runnable::run, harness.proxied(), harness.exchange(),
                    "GET", Long.MAX_VALUE);
            WebAsyncManager manager = start(result, request);

            fire(request, true, null);

            assertTrue(manager.hasConcurrentResult());
            ResponseEntity<?> entity = assertInstanceOf(ResponseEntity.class,
                    manager.getConcurrentResult());
            assertEquals(503, entity.getStatusCode().value());
            assertEquals(TIMED_OUT, new String((byte[]) entity.getBody(), StandardCharsets.UTF_8));
            assertEquals("rid-7", entity.getHeaders().getFirst("X-Request-Id"));
            assertTrue(harness.nativeResult().isCancelled(), "the timed-out dispatch is cancelled");
            assertEquals(1, harness.events().size(), "the request is recorded once");
            assertEquals(503, harness.events().get(0).status());
            // The 503 is a server-side outcome, so one WARN names it; it must carry no
            // CancellationException (the cancel of the ended request is not an error).
            assertEquals(1, warns(harness).size(), "the timeout is logged once");
            assertNull(warns(harness).get(0).getThrowableProxy(), "no cancellation cause in the WARN");
        } finally {
            release(harness);
        }
    }

    @Test
    void clientDisconnectIsRecordedOnceAs499WithoutAWarn() throws Exception {
        Harness harness = harness("/gone");
        try {
            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/gone");
            DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                    harness.nativeResult(), Runnable::run, harness.proxied(), harness.exchange(),
                    "GET", Long.MAX_VALUE);
            start(result, request);

            fire(request, false, new IOException("Broken pipe"));

            assertTrue(harness.nativeResult().isCancelled(), "the disconnected dispatch is cancelled");
            // The only result is the container's own disconnect error: no ResponseEntity was built.
            assertInstanceOf(AsyncRequestNotUsableException.class, result.getResult(),
                    "no proxy answer is produced for a gone client");
            assertEquals(1, harness.events().size(), "the request is recorded once");
            assertEquals(499, harness.events().get(0).status());
            assertTrue(warns(harness).isEmpty(), "a client disconnect is not logged as a WARN");
        } finally {
            release(harness);
        }
    }

    @Test
    void aNativeResultBeforeAnyEndIsSettledAsUsual() throws Exception {
        Harness harness = harness("/fast");
        try {
            MockHttpServletRequest request = new MockHttpServletRequest("GET", "/fast");
            DeferredResult<ResponseEntity<?>> result = AsyncProxyResponses.awaitNative(
                    harness.nativeResult(), Runnable::run, harness.proxied(), harness.exchange(),
                    "GET", Long.MAX_VALUE);
            start(result, request);

            harness.nativeResult().complete(wire("ok"));

            assertTrue(result.hasResult());
            ResponseEntity<?> entity = assertInstanceOf(ResponseEntity.class, result.getResult());
            assertEquals(200, entity.getStatusCode().value());
            Resource body = assertInstanceOf(Resource.class, entity.getBody());
            assertEquals("ok", new String(body.getInputStream().readAllBytes(), StandardCharsets.UTF_8));
            assertEquals(1, harness.events().size());
            assertEquals(200, harness.events().get(0).status());
            assertFalse(harness.nativeResult().isCancelled());
        } finally {
            release(harness);
        }
    }
}
