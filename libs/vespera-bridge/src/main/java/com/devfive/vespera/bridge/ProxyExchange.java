package com.devfive.vespera.bridge;

import org.slf4j.Logger;
import org.slf4j.MDC;

import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicIntegerFieldUpdater;
import java.util.function.Supplier;

/**
 * Per-request observation state of {@link VesperaProxyController}: filled in
 * as the request is resolved, then {@link #complete completed} once —
 * logging panics / 5xx at WARN and notifying every {@link DispatchObserver}.
 *
 * <p>The app reported to logs and observers is bounded by {@link AppTags}:
 * the client-selected name only when it is a known app, else
 * {@link AppTags#UNKNOWN}.  Completion is thread-safe (the ASYNC path can race
 * a Spring async timeout against the native completion; the first wins) and
 * runs with the request id in the SLF4J MDC, whichever thread calls it.
 *
 * <p>Package-private: an internal collaborator of the proxy controller. The
 * servlet proxy's exchange is its {@link ProxyHeaderSource}.
 */
class ProxyExchange {
    private final Logger log;
    private final List<DispatchObserver> observers;
    private final AppTags appTags;
    private final long startNanos = System.nanoTime();
    final String method;
    final String requestId;
    /** Client-selected app ({@code null} = default); never reported verbatim. */
    String app;
    DispatchMode mode;
    String path;
    /** Whether the request was handed to the native dispatch. */
    volatile boolean reachedRust;
    /**
     * The status Rust answered with (its header was applied: a streamed header,
     * or a buffered wire response), {@code 0} while Rust has not answered. Set
     * only by the WebFlux handler ({@code VesperaReactiveProxyHandler}); it
     * decides the app tag of a client cancel ({@link #completeCancelled}), where
     * {@link #reachedRust} alone would also count a request still pending at the
     * cancel, and where the 499 outcome must not stand in for Rust's status.
     */
    volatile int rustStatus;
    /**
     * Set when the Rust wire carried {@code "handler_ran":"true"}: the handler
     * ran but its response could not be delivered (a refused DIRECT overflow
     * stash). For an unsafe method the WARN line says so: retrying it
     * blindly would repeat the handler's side effects.
     */
    volatile boolean handlerRan;
    /** 0 until {@link #complete} ran (field updater: no AtomicBoolean per request). */
    private volatile int completed;
    private static final AtomicIntegerFieldUpdater<ProxyExchange> COMPLETED =
            AtomicIntegerFieldUpdater.newUpdater(ProxyExchange.class, "completed");

    ProxyExchange(Logger log, List<DispatchObserver> observers, String method, String requestId) {
        this(log, observers, new AppTags(null), method, requestId);
    }

    ProxyExchange(Logger log, List<DispatchObserver> observers, AppTags appTags,
            String method, String requestId) {
        this.log = log;
        this.observers = observers;
        this.appTags = appTags;
        this.method = method;
        this.requestId = requestId;
    }

    /**
     * Record that the request is actually served by {@code served} (a DIRECT
     * request downgraded to SYNC or re-routed through STREAMING), so the
     * reported {@link DispatchEvent#mode()} names the path that ran.
     * {@code exchange} may be {@code null} (direct calls from tests).
     */
    static void servedAs(ProxyExchange exchange, DispatchMode served) {
        if (exchange != null) {
            exchange.mode = served;
        }
    }

    /** Whether {@link #complete} already ran. */
    boolean isCompleted() {
        return completed != 0;
    }

    /** Record that Rust answered with {@code status} (its response header is applied). */
    void markRustAnswered(int status) {
        rustStatus = status;
    }

    /**
     * The WebFlux client went away before the request ended: report
     * {@code status} with the app tag learned only from a Rust answer that
     * already arrived ({@link #rustStatus}, set only on the WebFlux path), and
     * judged by the status Rust answered: the 499 outcome is not a handler
     * status, so a name Rust rejected before lookup (404, 503, ...) stays
     * unlearned. A buffered request still pending at the cancel never teaches
     * the client-selected name. Only the WebFlux handler calls this.
     */
    void completeCancelled(int status, boolean panicked) {
        reachedRust = rustStatus != 0;
        finish(status, rustStatus, panicked, null);
    }

    /** Report the outcome; only the first call counts. */
    void complete(int status, boolean panicked) {
        complete(status, panicked, null);
    }

    /**
     * Report the outcome with the failure that caused it, if any. The WARN
     * line (panic / 5xx) carries {@code cause} as its throwable, so one
     * failure produces one WARN, never a second line for the same request.
     */
    void complete(int status, boolean panicked, Throwable cause) {
        finish(status, status, panicked, cause);
    }

    /**
     * Report {@code status}, judging the app tag by {@code tagStatus} (the
     * status the tag is learned from: the outcome itself, or Rust's answer on a
     * client cancel).
     */
    private void finish(int status, int tagStatus, boolean panicked, Throwable cause) {
        if (!COMPLETED.compareAndSet(this, 0, 1)) {
            return;
        }
        // tag() may learn the app name: always called.
        String appName = appTags.tag(app, tagStatus, panicked, reachedRust);
        boolean warn = panicked || status >= 500;
        if (!warn && observers.isEmpty()) {
            // Nothing to log or notify: skip the clock and the MDC swap.
            return;
        }
        long durationNanos = System.nanoTime() - startNanos;
        // The request id in the MDC (as withMdc does), inline: no capturing lambda.
        String previous = null;
        boolean swapped = false;
        if (requestId != null) {
            previous = MDC.get(VesperaProxyController.MDC_REQUEST_ID);
            if (!requestId.equals(previous)) {
                MDC.put(VesperaProxyController.MDC_REQUEST_ID, requestId);
                swapped = true;
            }
        }
        try {
            report(status, panicked, cause, durationNanos, appName, warn);
        } finally {
            if (swapped) {
                restoreMdc(previous);
            }
        }
    }

    private void report(int status, boolean panicked, Throwable cause, long durationNanos,
            String appName, boolean warn) {
        if (warn) {
            // A null trailing argument is ignored by SLF4J: same line, no cause.
            log.warn("vespera {} {} {} app={} mode={} status={} latency={}ms requestId={}",
                    panicked ? "Rust panic on"
                            : handlerRan && !HttpMethods.isSafe(method)
                                    ? "handler already ran (response lost; do not retry blindly) on"
                                    : "server error on",
                    method, path, appName, mode, status,
                    TimeUnit.NANOSECONDS.toMillis(durationNanos), requestId, cause);
        }
        int count = observers.size();
        if (count == 0) {
            return;
        }
        DispatchEvent event = new DispatchEvent(
                appName, mode, method, path, status, durationNanos, panicked, requestId);
        for (int i = 0; i < count; i++) {
            DispatchObserver observer = observers.get(i);
            try {
                observer.onComplete(event);
            } catch (VirtualMachineError fatal) {
                throw fatal;
            } catch (Throwable failure) {
                // Not only what Java lets it throw: Kotlin declares no checked exceptions, and its
                // TODO() and a class that is missing at run time are Errors.
                log.warn("DispatchObserver {} failed", observer, failure);
            }
        }
    }

    /**
     * Run {@code body} with {@code requestId} in the MDC (key
     * {@link VesperaProxyController#MDC_REQUEST_ID}), restoring the previous
     * value afterwards — for work on threads other than the request thread.
     */
    static <T> T withMdc(String requestId, Supplier<T> body) {
        if (requestId == null) {
            return body.get();
        }
        String previous = MDC.get(VesperaProxyController.MDC_REQUEST_ID);
        if (requestId.equals(previous)) {
            // Already in place (the request thread): nothing to swap back.
            return body.get();
        }
        MDC.put(VesperaProxyController.MDC_REQUEST_ID, requestId);
        try {
            return body.get();
        } finally {
            restoreMdc(previous);
        }
    }

    /** Put back the request-id MDC value that was there before ({@code null}: none). */
    static void restoreMdc(String previous) {
        if (previous == null) {
            MDC.remove(VesperaProxyController.MDC_REQUEST_ID);
        } else {
            MDC.put(VesperaProxyController.MDC_REQUEST_ID, previous);
        }
    }
}
