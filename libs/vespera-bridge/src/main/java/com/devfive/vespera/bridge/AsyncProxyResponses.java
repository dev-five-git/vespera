package com.devfive.vespera.bridge;

import org.slf4j.Logger;
import org.slf4j.LoggerFactory;
import org.springframework.http.HttpStatus;
import org.springframework.http.ResponseEntity;
import org.springframework.web.context.request.async.DeferredResult;
import org.springframework.web.server.ResponseStatusException;

import java.io.IOException;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Set;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.BiConsumer;
import java.util.function.Supplier;

/**
 * The static {@code ASYNC} helpers of {@link VesperaProxyController}: the
 * {@link DeferredResult} with its timeout response, the failure → response
 * mapping, and the capped response-entity build. Package-private + static so
 * each is unit-testable without a live JNI dispatch.
 */
final class AsyncProxyResponses {

    private static final Logger LOG = LoggerFactory.getLogger(AsyncProxyResponses.class);

    private AsyncProxyResponses() {}

    /**
     * The ASYNC {@link DeferredResult} (Spring's default async timeout). Its
     * timeout result is the {@link ProxyErrors} plain-text {@code 503} with
     * the request id echoed: without one, Spring raises
     * {@code AsyncRequestTimeoutException}, which Spring Boot renders through
     * its {@code /error} page instead of the proxy's error shape.
     */
    static DeferredResult<ResponseEntity<?>> newAsyncResult(ProxyServletResponse response) {
        DeferredResult<ResponseEntity<?>> result =
                new DeferredResult<>(null, () -> asyncTimeoutResponse(response));
        response.answeredBy(result);
        return result;
    }

    /**
     * Wire the ASYNC {@link DeferredResult} to the native future. Whichever end
     * of the async request comes first — Spring's timeout, a container error
     * such as the client disconnecting, or the request completing — closes the
     * response to the executor-side entity build, marks the request ended and
     * cancels the native dispatch. The ended mark is set BEFORE the cancel: the
     * cancelled future settles its dependent stage synchronously on this very
     * thread, and that settle must answer nothing, so the timeout keeps the
     * documented {@code 503 "timed out"} body (Spring's timeout result) and a
     * disconnect is reported once as {@code 499} with no WARN. A native result
     * that lands before any end settles the result as usual.
     */
    static DeferredResult<ResponseEntity<?>> awaitNative(CompletableFuture<byte[]> nativeResult,
            Executor executor, ProxyServletResponse response, ProxyExchange exchange,
            String method, long cap) {
        return awaitNative(nativeResult, executor, AsyncAdmission.UNBOUNDED, response, exchange, method, cap);
    }

    /**
     * {@link #awaitNative(CompletableFuture, Executor, ProxyServletResponse, ProxyExchange, String, long)}
     * for a dispatch whose permit the caller already holds: {@code admission}
     * is released exactly once, when the dispatch settles (answered, timed out,
     * disconnected or cancelled). The release runs inside the pool task, just
     * before the worker returns, so a completion admitted in that window can
     * still be refused: it is then built on the completing thread (see
     * {@link #buildOn}), never answered {@code 503}.
     */
    static DeferredResult<ResponseEntity<?>> awaitNative(CompletableFuture<byte[]> nativeResult,
            Executor executor, AsyncAdmission admission, ProxyServletResponse response,
            ProxyExchange exchange, String method, long cap) {
        DeferredResult<ResponseEntity<?>> result = newAsyncResult(response);
        AtomicBoolean ended = new AtomicBoolean();
        // The build claim, shared with buildOn: whoever wins it owns the single
        // release of the admitted permit (see end below and finish).
        AtomicBoolean claimed = new AtomicBoolean();
        Runnable end = () -> {
            ended.set(true);
            response.closeAsync();
            // A build that will never run (a discarding executor dropped the task, or
            // it is still queued behind a request that already ended) would hold the
            // permit forever: the request's end claims the build and returns the permit.
            if (claimed.compareAndSet(false, true)) {
                admission.release();
            }
            nativeResult.cancel(false);
        };
        result.onTimeout(() -> {
            end.run();
            exchange.complete(HttpStatus.SERVICE_UNAVAILABLE.value(), response.panicked());
        });
        result.onError(failure -> {
            end.run();
            reportAsyncError(exchange, failure, response.panicked());
        });
        // Any other end of the async request (a no-op once the result is in).
        result.onCompletion(end);
        nativeResult.whenComplete((wireResp, failure) -> {
            if (failure != null) {
                // An ended request already returned the permit (it claimed first).
                if (claimed.compareAndSet(false, true)) {
                    finish(result, exchange, response, ended, admission, null, failure);
                }
                return;
            }
            buildOn(executor, claimed,
                    () -> ProxyExchange.withMdc(exchange.requestId,
                            () -> buildCappedAsyncResponseEntity(wireResp, method, cap, response)),
                    (built, buildFailure) -> finish(
                            result, exchange, response, ended, admission, built, buildFailure));
        });
        return result;
    }

    /**
     * A dispatch refused at admission: the executor has no room for its
     * completion, so Rust is never called and the client gets the
     * {@code 503 "vespera: async response executor saturated"} backpressure answer.
     */
    static DeferredResult<ResponseEntity<?>> refused(ProxyServletResponse response,
            ProxyExchange exchange) {
        DeferredResult<ResponseEntity<?>> result = newAsyncResult(response);
        settle(result, exchange, response, null,
                new RejectedExecutionException("async response executor saturated"));
        return result;
    }

    /**
     * Build the response on {@code executor}; when the executor throws before the
     * task has claimed the build (a refusal, or an Error such as a failed thread
     * start, after which the task was never enqueued) build it on the calling
     * thread instead, so an executed Rust response is never answered with a
     * {@code 503} or a {@code 500}. {@code claimed} is shared with the request's
     * end (see awaitNative): a build the request already gave up on is never run.
     */
    private static void buildOn(Executor executor, AtomicBoolean claimed,
            Supplier<ResponseEntity<?>> build, BiConsumer<ResponseEntity<?>, Throwable> done) {
        // The request already ended and returned the permit: nothing is submitted.
        if (claimed.get()) {
            return;
        }
        // Exactly one path runs the build: the task, this caller and the request's end
        // all try to claim it, so a throw from execute() after the task was queued (or
        // run inline) can never build (and release the permit) a second time.
        AtomicBoolean taskRan = new AtomicBoolean();
        try {
            executor.execute(() -> {
                taskRan.set(true);
                if (claimed.compareAndSet(false, true)) {
                    buildThenDone(build, done);
                }
            });
        } catch (Throwable thrown) {
            if (claimed.compareAndSet(false, true)) {
                buildThenDone(build, done);
            } else if (taskRan.get()) {
                // The task already ran (an inline executor, or a queued task another
                // thread took): nothing is rebuilt, but the throw is logged, not dropped.
                LOG.error("vespera: async response executor threw after accepting the response",
                        thrown);
            } else {
                // The request ended while the executor refused the task: its end already
                // returned the permit, so this is expected and not an error.
                LOG.debug("vespera: async response executor refused a build for an ended request",
                        thrown);
            }
        }
    }

    /**
     * Runs {@code build} and reports its outcome exactly once. Every throwable
     * is a failure, Errors included: one that escaped would leave the ASYNC
     * result unsettled and its admitted permit unreleased.
     */
    static void buildThenDone(Supplier<ResponseEntity<?>> build,
            BiConsumer<ResponseEntity<?>, Throwable> done) {
        ResponseEntity<?> built;
        try {
            built = build.get();
        } catch (Throwable failure) {
            done.accept(null, failure);
            return;
        }
        done.accept(built, null);
    }

    /**
     * Settles the result (unless the request already ended) and releases the admitted
     * permit. It runs on the completing thread, and inside {@code execute} for an inline
     * executor, so a failure here must not escape to a caller that drops it: it is logged
     * with the request id, and a result still unsettled answers {@code 500}.
     */
    private static void finish(DeferredResult<ResponseEntity<?>> result, ProxyExchange exchange,
            ProxyServletResponse response, AtomicBoolean ended, AsyncAdmission admission,
            ResponseEntity<?> built, Throwable failure) {
        try {
            if (!ended.get()) {
                settle(result, exchange, response, built, failure);
            }
        } catch (Throwable settleFailure) {
            ProxyExchange.withMdc(exchange.requestId, () -> {
                LOG.error("vespera: settling the async response failed", settleFailure);
                return null;
            });
            // A settle that failed before completing the exchange still reports its 500 once;
            // complete() is idempotent, and a result that was already set is not reported again.
            if (result.setResult(errorAnswer(ProxyErrors.entity(500, "vespera: async response failed"), response))) {
                exchange.complete(500, response.panicked());
            }
        } finally {
            admission.release();
        }
    }

    static ResponseEntity<?> asyncTimeoutResponse(ProxyServletResponse response) {
        return errorAnswer(ProxyErrors.entity(
                HttpStatus.SERVICE_UNAVAILABLE.value(), "vespera: async dispatch timed out"), response);
    }

    /**
     * {@code error} as the ASYNC result: for the advice to write
     * ({@link AsyncAnswer}), or — no advice — with the request id echoed for
     * Spring to write.
     */
    private static ResponseEntity<?> errorAnswer(ResponseEntity<byte[]> error, ProxyServletResponse proxied) {
        if (proxied != null && proxied.adviceWrites()) {
            return AsyncAnswer.error(error);
        }
        String idHeader = proxied == null ? null : proxied.requestIdHeader();
        if (idHeader == null) {
            return error;
        }
        // Builder only: HttpHeaders' copy methods differ between Spring 6 and 7.
        return ResponseEntity.status(error.getStatusCode())
                .headers(error.getHeaders())
                .header(idHeader, proxied.requestId())
                .body(error.getBody());
    }

    /**
     * The status reported for a container-signalled async error
     * ({@code DeferredResult.onError}): a client that went away (an
     * {@link IOException} anywhere in the chain — Tomcat's
     * {@code ClientAbortException}, Spring's {@code AsyncRequestNotUsableException},
     * Jetty's {@code EofException}) is {@value VesperaReactiveProxyHandler#CLIENT_CLOSED_REQUEST}
     * (the WebFlux proxy's status for the same event, no WARN), anything else
     * {@code 500}.
     */
    static int asyncErrorStatus(Throwable failure) {
        return causeOfType(failure, IOException.class)
                ? VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST : 500;
    }

    /**
     * Report a container-signalled async error once: a client disconnect as
     * {@code 499}, anything else as {@code 500}. Either way the failure never
     * carried a Rust answer (the container failed before the native result
     * was delivered), so the request is not "answered by a handler" and the
     * client-selected app stays out of the learned tags. A non-disconnect
     * failure is logged by the exchange's single WARN line, with its cause and
     * the request id; the response body stays generic.
     */
    static void reportAsyncError(ProxyExchange exchange, Throwable failure, boolean panicked) {
        exchange.reachedRust = false;
        int status = asyncErrorStatus(failure);
        exchange.complete(status, panicked, status == 499 ? null : failure);
    }

    /**
     * Map an async-dispatch failure to a {@link ProxyErrors} plain-text
     * response: a saturated-executor rejection becomes a
     * {@code 503 Service Unavailable} backpressure signal, a
     * {@link ResponseStatusException} (e.g. the buffered-response cap) its
     * status, anything else a {@code 500}. The request id is echoed like every
     * other mode's proxy errors.
     */
    static ResponseEntity<?> asyncFailureToResponse(Throwable ex, ProxyServletResponse proxied) {
        return errorAnswer(asyncFailureToResponse(ex), proxied);
    }

    /**
     * Settle the ASYNC result with the native outcome: {@code built} on
     * success, else the mapped failure. The result is set once, and only the
     * call that set it completes the exchange (a timeout or a container error
     * completed it already); a failure's cause rides along as the exchange's
     * one WARN line, never as a second log line of its own.
     */
    static void settle(DeferredResult<ResponseEntity<?>> result, ProxyExchange exchange,
            ProxyServletResponse response, ResponseEntity<?> built, Throwable failure) {
        ResponseEntity<?> entity = failure == null
                ? built : asyncFailureToResponse(failure, response);
        if (result.setResult(entity)) {
            exchange.complete(entity.getStatusCode().value(), response.panicked(),
                    failure == null ? null : unwrapCompletion(failure));
        }
    }

    static ResponseEntity<byte[]> asyncFailureToResponse(Throwable ex) {
        if (isRejectedExecution(ex)) {
            return ProxyErrors.entity(HttpStatus.SERVICE_UNAVAILABLE.value(),
                    "vespera: async response executor saturated");
        }
        Throwable cause = unwrapCompletion(ex);
        if (cause instanceof CancellationException) {
            // Only an ended request cancels the native dispatch, and awaitNative
            // never settles such a request, so no entity built here is sent. The
            // answer is a defensive fallback for a cancel that reaches settle
            // from elsewhere; the timeout and disconnect answers come from
            // awaitNative's onTimeout / onError, not from this entity.
            return ProxyErrors.entity(HttpStatus.SERVICE_UNAVAILABLE.value(),
                    "vespera: dispatch cancelled");
        }
        if (cause instanceof ResponseStatusException rejected) {
            return ProxyErrors.entity(rejected.getStatusCode().value(), rejected.getReason());
        }
        return ProxyErrors.entity(500, ProxyErrors.describe(cause));
    }

    /** The failure behind a {@link CompletionException} wrapper (the throwable itself otherwise). */
    static Throwable unwrapCompletion(Throwable ex) {
        return ex instanceof CompletionException && ex.getCause() != null ? ex.getCause() : ex;
    }

    /** Whether {@code ex} (or any cause in its chain) is a rejected submission. */
    static boolean isRejectedExecution(Throwable ex) {
        return causeOfType(ex, RejectedExecutionException.class);
    }

    /**
     * Whether {@code ex} or any cause in its chain is a {@code type}. Each
     * throwable is visited once, so a cause cycle ({@code a.initCause(b)}
     * with {@code b} caused by {@code a} is legal) ends the walk instead of
     * spinning forever.
     */
    private static boolean causeOfType(Throwable ex, Class<? extends Throwable> type) {
        Set<Throwable> seen = Collections.newSetFromMap(new IdentityHashMap<>());
        for (Throwable t = ex; t != null && seen.add(t); t = t.getCause()) {
            if (type.isInstance(t)) {
                return true;
            }
        }
        return false;
    }

    /**
     * Build the buffered {@code ASYNC} response entity, enforcing the
     * {@code vespera.bridge.max-buffered-response-bytes} cap FIRST — parity with
     * the {@code SYNC} path. Without this a custom {@link DispatchModeResolver}
     * returning {@link DispatchMode#ASYNC} would heap-buffer an arbitrarily
     * large Rust response (retained until Spring finishes writing it),
     * defeating the cap and risking OOM / GC pressure. Runs on the async
     * response executor (NOT the Tokio completion thread), or, when the executor
     * refuses the task before claiming it, on the completing thread (see buildOn),
     * so the cap check stays off the native worker on the normal path. The
     * answer keeps {@code wire} itself, no copy of its body: an
     * {@link AsyncAnswer} for the advice, or — no advice — a complete entity
     * ({@link WireResponseWriter#buildAsyncResponseEntityFromWire}).
     */
    static ResponseEntity<?> buildCappedAsyncResponseEntity(
            byte[] wire, String method, long maxBufferedResponseBytes,
            ProxyServletResponse response) {
        VesperaProxyController.rejectOversizedBufferedResponse(wire, maxBufferedResponseBytes, response);
        return response != null && response.adviceWrites()
                ? AsyncAnswer.rust(wire, method, response)
                : WireResponseWriter.buildAsyncResponseEntityFromWire(wire, method, response);
    }
}
