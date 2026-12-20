package com.devfive.vespera.bridge;

import io.micrometer.core.instrument.MeterRegistry;
import io.micrometer.core.instrument.Timer;

import java.util.Objects;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReferenceArray;

/**
 * {@link DispatchObserver} recording the Micrometer timer
 * {@value #METER_NAME}, tagged {@code app}, {@code mode}, {@code status} and
 * {@code outcome} ({@code INFORMATIONAL} / {@code SUCCESS} /
 * {@code REDIRECTION} / {@code CLIENT_ERROR} / {@code SERVER_ERROR}, or
 * {@code PANIC} for a caught Rust panic). Autoconfigured when a
 * {@link MeterRegistry} bean exists.
 *
 * <p>Tag cardinality is bounded: the {@code app} tag is the
 * {@link DispatchEvent#app()} the proxy reports, which is a known app or
 * {@code UNKNOWN} — never the raw client-selected name — and {@code status}
 * is the numeric code for {@code 100..599} and {@code OTHER} for any other
 * value. Timers are cached per tag combination (an allocation-free lookup:
 * per app, then by mode / panicked, then by status) instead of being looked
 * up through a builder per request.
 */
public class MicrometerDispatchObserver implements DispatchObserver {
    public static final String METER_NAME = "vespera.bridge.dispatch";

    /** Hard cap on cached timers; beyond it a timer is looked up per event (never unbounded memory). */
    static final int MAX_CACHED_TIMERS = 4096;

    /** Hard cap on cached app names (the app tag is bounded upstream; a custom caller may not be). */
    static final int MAX_CACHED_APPS = 256;

    /** Status slots: {@code 100..599} by code, plus one for {@code OTHER}. */
    private static final int STATUS_SLOTS = 501;
    private static final int OTHER_STATUS_SLOT = 500;
    private static final DispatchMode[] MODES = DispatchMode.values();
    /** Mode slots: each {@link DispatchMode}, plus one for {@code null}; times two for panicked. */
    private static final int MODE_SLOTS = (MODES.length + 1) * 2;

    private final MeterRegistry registry;
    /** app -> [mode, panicked] -> [status] -> timer; leaves allocated on first use. */
    private final ConcurrentHashMap<String, AtomicReferenceArray<AtomicReferenceArray<Timer>>> timers =
            new ConcurrentHashMap<>();
    /** The {@code null} (default) app's table (a ConcurrentHashMap key cannot be null). */
    private volatile AtomicReferenceArray<AtomicReferenceArray<Timer>> defaultAppTimers;
    private final AtomicInteger cachedTimers = new AtomicInteger();

    public MicrometerDispatchObserver(MeterRegistry registry) {
        this.registry = Objects.requireNonNull(registry, "registry");
    }

    @Override
    public void onComplete(DispatchEvent event) {
        timer(event.app(), event.mode(), event.status(), event.panicked())
                .record(event.durationNanos(), TimeUnit.NANOSECONDS);
    }

    private Timer timer(String app, DispatchMode mode, int status, boolean panicked) {
        AtomicReferenceArray<AtomicReferenceArray<Timer>> byMode = appTable(app);
        if (byMode == null) {
            return register(app, mode, status, panicked);
        }
        int modeSlot = ((mode == null ? MODES.length : mode.ordinal()) << 1) | (panicked ? 1 : 0);
        AtomicReferenceArray<Timer> byStatus = byMode.get(modeSlot);
        if (byStatus == null) {
            byMode.compareAndSet(modeSlot, null, new AtomicReferenceArray<>(STATUS_SLOTS));
            byStatus = byMode.get(modeSlot);
        }
        int statusSlot = status >= 100 && status <= 599 ? status - 100 : OTHER_STATUS_SLOT;
        Timer timer = byStatus.get(statusSlot);
        if (timer != null) {
            return timer;
        }
        // Registering an existing id returns the registered meter: a race only
        // looks the same timer up twice.
        timer = register(app, mode, status, panicked);
        if (cachedTimers.get() < MAX_CACHED_TIMERS && byStatus.compareAndSet(statusSlot, null, timer)) {
            cachedTimers.incrementAndGet();
        }
        return timer;
    }

    /** The app's timer table, created on first use; {@code null} past {@link #MAX_CACHED_APPS}. */
    private AtomicReferenceArray<AtomicReferenceArray<Timer>> appTable(String app) {
        if (app == null) {
            AtomicReferenceArray<AtomicReferenceArray<Timer>> table = defaultAppTimers;
            if (table == null) {
                synchronized (this) {
                    table = defaultAppTimers;
                    if (table == null) {
                        table = new AtomicReferenceArray<>(MODE_SLOTS);
                        defaultAppTimers = table;
                    }
                }
            }
            return table;
        }
        AtomicReferenceArray<AtomicReferenceArray<Timer>> table = timers.get(app);
        if (table != null || timers.size() >= MAX_CACHED_APPS) {
            return table;
        }
        return timers.computeIfAbsent(app, ignored -> new AtomicReferenceArray<>(MODE_SLOTS));
    }

    private Timer register(String app, DispatchMode mode, int status, boolean panicked) {
        return Timer.builder(METER_NAME)
                .description("Requests proxied to the Rust vespera engine")
                .tag("app", app == null ? AppNameResolver.DEFAULT_APP : app)
                .tag("mode", mode == null ? "NONE" : mode.name())
                .tag("status", statusTag(status))
                .tag("outcome", outcome(status, panicked))
                .register(registry);
    }

    static String statusTag(int status) {
        return status >= 100 && status <= 599 ? Integer.toString(status) : "OTHER";
    }

    static String outcome(int status, boolean panicked) {
        if (panicked) {
            return "PANIC";
        }
        if (status >= 500) {
            return "SERVER_ERROR";
        }
        if (status >= 400) {
            return "CLIENT_ERROR";
        }
        if (status >= 300) {
            return "REDIRECTION";
        }
        return status >= 200 ? "SUCCESS" : "INFORMATIONAL";
    }
}
