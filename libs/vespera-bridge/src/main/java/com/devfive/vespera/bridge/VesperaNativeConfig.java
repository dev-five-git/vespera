package com.devfive.vespera.bridge;

import java.lang.System.Logger.Level;

/**
 * Process-wide Rust-engine configuration seeded through the optional
 * {@code VesperaBridge.configure*0} JNI hooks.
 *
 * <p>Split out of {@link VesperaBridge} so the pending-config bookkeeping
 * lives in one place.  Most {@code configure*0} hooks stay declared in
 * {@link VesperaBridge}; the hooks declared in this class
 * ({@code configureMaxRequestProducers0}, {@code configureDefaultJsonContentType0},
 * the {@code configureDirectStash*0} trio, {@code startRuntime0}) are bound to this class's JNI symbol names.  Every knob follows the same
 * <em>pending-config</em> pattern as {@code configureStreaming}: a value set
 * before {@link VesperaBridge#init(String)} is stored and applied right after
 * the native library loads (before any dispatch); a value set afterwards is
 * applied immediately.  Precedence: programmatic &gt; system property &gt;
 * Rust-side environment variable &gt; built-in default.  A programmatic value
 * set before {@code init} is the one {@link #applyAfterLoad} hands to the
 * first-wins Rust setter at {@code init}, in place of the system property
 * (the property is not applied as well).  A programmatic value set after
 * {@code init} is refused by the Rust side when the knob's value was already
 * fixed, for example by the system property applied at {@code init}.
 *
 * <p>Every hook returns whether the Rust side applied the value.  A
 * {@code false} (the setting was already fixed — e.g. the runtime already
 * started or an earlier dispatch read the value) is logged as a warning
 * instead of being silently dropped.  A native library that predates a hook
 * ({@link UnsatisfiedLinkError}) is tolerated: the knob falls back to the
 * Rust-side environment variable / default, with a warning only when a value
 * was actually requested.
 */
final class VesperaNativeConfig {

    private VesperaNativeConfig() {}

    @FunctionalInterface
    interface StreamingConfigurator {
        boolean configure(int chunkBytes, int channelCapacity);
    }

    @FunctionalInterface
    interface LongConfigurator {
        boolean configure(long value);
    }

    /**
     * One single-valued knob: its system property, the value meaning
     * "not configured" ({@code unset} — the Rust side leaves the setting
     * untouched for it), the native hook and the pending programmatic value.
     */
    static final class Knob {
        final String label;
        final String property;
        final long unset;
        /** {@code null} for the knobs of this class: {@link #handOver} knows their hooks. */
        private final LongConfigurator hook;
        private volatile Long pending;
        /** Last value the native side confirmed applying, or {@link Long#MIN_VALUE}. */
        private volatile long applied = Long.MIN_VALUE;
        /** Range the native side clamps a set value to (see {@link #range}). */
        private long min = Long.MIN_VALUE;
        private long max = Long.MAX_VALUE;

        /**
         * Declare the range the native side clamps this knob to. A set value
         * outside it is still handed over (the native clamp decides), but not
         * silently: {@link #apply} logs a WARNING naming the value in effect.
         */
        Knob range(long min, long max) {
            this.min = min;
            this.max = max;
            return this;
        }

        /** The value the native side uses for a set {@code value}. */
        long clamped(long value) {
            return Math.max(min, Math.min(max, value));
        }

        Knob(String label, String property, long unset) {
            this(label, property, unset, null);
        }

        /** A knob with a native side of its own (tests). */
        Knob(String label, String property, long unset, LongConfigurator hook) {
            this.label = label;
            this.property = property;
            this.unset = unset;
            this.hook = hook;
        }

        /** Pending programmatic value, else the system property, else {@code unset}. */
        long resolve() {
            Long value = pending;
            if (value != null) {
                return value;
            }
            return this == DEFAULT_JSON_CONTENT_TYPE
                    ? booleanProperty(property, unset) : longProperty(property, unset);
        }

        /**
         * Whether {@code value} means "leave this setting untouched": every
         * value at or below the knob's {@code unset} sentinel ({@code <= 0}
         * for the runtime knobs whose sentinel is {@code 0}, {@code < 0} for
         * the knobs whose sentinel is {@code -1}).
         */
        boolean isUnset(long value) {
            return value <= unset;
        }

        /**
         * Store (before init) or apply (after init) a programmatic value.  An
         * unset value is neither stored nor applied, so it never shadows the
         * system property / environment variable for this knob.
         */
        boolean set(long value, boolean nativeLoaded) {
            if (isUnset(value)) {
                return true;
            }
            if (!nativeLoaded) {
                pending = value;
                return true;
            }
            return apply(value, hook);
        }

        boolean apply(long value, LongConfigurator configurator) {
            try {
                boolean ok = configurator == null ? handOver(label, value) : configurator.configure(value);
                if (!ok) {
                    warnNotApplied(label + "=" + value);
                } else if (!isUnset(value)) {
                    applied = clamped(value);
                    warnIfClamped(label, property, value, applied, min, max);
                }
                return ok;
            } catch (UnsatisfiedLinkError olderNativeLibrary) {
                if (value != unset) {
                    warnUnsupported(label + "=" + value);
                }
                return false;
            }
        }

        /** Hand over what is configured; the native side has nothing to do for an unset value. */
        void applyResolved() {
            long value = resolve();
            if (!isUnset(value)) {
                apply(value, hook);
            }
        }

        /**
         * Whether a value was configured explicitly: a programmatic value is
         * pending, the native side already confirmed applying one (a
         * {@code configure*} call after {@link VesperaBridge#init(String)}),
         * or the system property holds a value {@link #longProperty} accepts
         * that is not {@linkplain #isUnset unset}. A malformed or blank
         * property is ignored (with its WARN) and an unset one leaves the
         * native default in place, so neither counts as configured.
         */
        boolean explicitlyConfigured() {
            return pending != null || applied != Long.MIN_VALUE || propertyParses();
        }

        private boolean propertyParses() {
            String raw;
            try {
                raw = System.getProperty(property);
            } catch (SecurityException denied) {
                return false;
            }
            if (raw == null) {
                return false;
            }
            try {
                // An unset value (-1, or 0 for a runtime knob) is handed to
                // the native side, which leaves its own default in place:
                // nothing was configured.
                return !isUnset(parseIntegerProperty(raw.trim()));
            } catch (NumberFormatException malformed) {
                return false;
            }
        }

        /**
         * Whether the native side is known to enforce a positive limit no
         * larger than {@code cap} (a confirmed applied value).
         */
        boolean enforcesAtMost(long cap) {
            long value = applied;
            return cap > 0 && value > 0 && value <= cap;
        }

        void clearPendingForTest() {
            pending = null;
            applied = Long.MIN_VALUE;
            defaultBufferedResponseCap = Long.MIN_VALUE;
        }
    }

    // `<= 0` leaves these untouched on the Rust side; `0` is the unset value.
    static final Knob RUNTIME_WORKER_THREADS = new Knob(
            "runtime.workerThreads", "vespera.runtime.workerThreads", 0).range(1, 1024);
    static final Knob RUNTIME_MAX_BLOCKING_THREADS = new Knob(
            "runtime.maxBlockingThreads", "vespera.runtime.maxBlockingThreads", 0).range(1, 8192);
    // `0` is meaningful (unlimited / disabled) for these; negative = untouched.
    static final Knob MAX_REQUEST_BYTES = new Knob(
            "limits.maxRequestBytes", "vespera.limits.maxRequestBytes", -1);
    static final Knob MAX_STREAMING_REQUEST_BYTES = new Knob(
            "limits.maxStreamingRequestBytes", "vespera.limits.maxStreamingRequestBytes", -1);
    static final Knob MAX_BUFFERED_RESPONSE_BYTES = new Knob(
            "limits.maxBufferedResponseBytes", "vespera.limits.maxBufferedResponseBytes", -1);
    static final Knob DISPATCH_TIMEOUT_MILLIS = new Knob(
            "dispatch.timeoutMillis", "vespera.dispatch.timeoutMillis", -1).range(0, 30L * 24 * 60 * 60 * 1000);
    static final Knob ASYNC_MAX_IN_FLIGHT = new Knob(
            "async.maxInFlight", "vespera.async.maxInFlight", -1).range(0, 1L << 24);

    // Concurrent bidirectional upload producers (blocking-pool threads);
    // `0` = unlimited, negative = untouched (env / default 256 applies).
    static final Knob MAX_REQUEST_PRODUCERS = new Knob(
            "streaming.maxRequestProducers", "vespera.streaming.maxRequestProducers", -1).range(0, 1L << 20);

    static native boolean configureMaxRequestProducers0(long maxProducers);

    // Cap on inline request-body pulls of a bidirectional dispatch (Rust
    // vespera_inprocess::set_streaming_inline_pulls, clamped to 0..=4096).
    // `0` = the inline fast path is off (every pull goes through the producer);
    // negative = untouched (env VESPERA_STREAMING_INLINE_PULLS / default 3).
    // An inline pull blocks the driving thread, so a handler's own timer around
    // a body read cannot fire while the host source blocks (see the Rust docs
    // of `streaming_inline_pulls`); the cap is opt-in for that reason.
    static final Knob STREAMING_INLINE_PULLS = new Knob(
            "streaming.inlinePulls", "vespera.streaming.inlinePulls", -1).range(0, 4096);

    static native boolean configureStreamingInlinePulls0(int pulls);

    // Whether a non-empty request body without a Content-Type is given
    // `application/json` (Rust default: yes).  1 = yes, 0 = no, -1 = untouched
    // (env VESPERA_DEFAULT_JSON_CONTENT_TYPE / default applies); the system
    // property is a boolean, in the words the variable takes.  The hook takes a
    // boolean, so the unset value never crosses JNI (it would fix the setting).
    static final Knob DEFAULT_JSON_CONTENT_TYPE = new Knob(
            "request.defaultJsonContentType", "vespera.request.defaultJsonContentType", -1);

    static native boolean configureDefaultJsonContentType0(boolean enabled);

    // DIRECT overflow stash ceilings (Rust vespera_inprocess::direct_stash_*):
    // negative = untouched (env VESPERA_DIRECT_STASH_* / default applies);
    // Rust clamps entries to 1..2^20, bytes to >= 1, the TTL to 100 ms..10 min
    // (crates/vespera_inprocess/src/config/direct_stash.rs); the same ranges
    // are declared here so a clamped value is logged instead of applied silently.
    static final Knob DIRECT_STASH_MAX_ENTRIES = new Knob(
            "direct.stash.maxEntries", "vespera.direct.stash.maxEntries", -1).range(1, 1L << 20);
    static final Knob DIRECT_STASH_MAX_BYTES = new Knob(
            "direct.stash.maxBytes", "vespera.direct.stash.maxBytes", -1).range(1, Long.MAX_VALUE);
    static final Knob DIRECT_STASH_TTL_MILLIS = new Knob(
            "direct.stash.ttlMillis", "vespera.direct.stash.ttlMillis", -1).range(100, 10L * 60 * 1000);

    static native boolean configureDirectStashMaxEntries0(long maxEntries);

    static native boolean configureDirectStashMaxBytes0(long maxBytes);

    static native boolean configureDirectStashTtlMillis0(long ttlMillis);

    /**
     * Configure the DIRECT overflow stash ceilings (pending-config pattern,
     * see {@link VesperaBridge#configureStreaming}; negative = untouched).
     * Used by {@code vespera.bridge.native.direct-stash-*}; outside Spring the
     * system properties {@code vespera.direct.stash.maxEntries} /
     * {@code maxBytes} / {@code ttlMillis} or the environment variables
     * {@code VESPERA_DIRECT_STASH_MAX_ENTRIES} / {@code _MAX_BYTES} /
     * {@code _TTL_MS} apply.
     *
     * @return {@code false} when a value could not be applied (logged)
     */
    static boolean configureDirectStash(long maxEntries, long maxBytes, long ttlMillis) {
        synchronized (VesperaBridge.class) {
            boolean loaded = VesperaBridge.nativeLoaded;
            boolean entries = DIRECT_STASH_MAX_ENTRIES.set(maxEntries, loaded);
            boolean bytes = DIRECT_STASH_MAX_BYTES.set(maxBytes, loaded);
            boolean ttl = DIRECT_STASH_TTL_MILLIS.set(ttlMillis, loaded);
            return entries && bytes && ttl;
        }
    }

    /**
     * Build the shared runtime now when native work waits for it (cron jobs
     * registered from {@code JNI_OnLoad}); a no-op otherwise.
     */
    static native boolean startRuntime0();

    /** The native default of {@link #MAX_BUFFERED_RESPONSE_BYTES} ({@code vespera_inprocess}): 256 MiB. */
    static final long DEFAULT_MAX_BUFFERED_RESPONSE_BYTES = 256L * 1024 * 1024;

    /**
     * The response-body cap the native buffered paths enforce, as far as the
     * Java side can tell ({@code 0} = unlimited): the value the native side
     * confirmed, else the pending programmatic one or the system property,
     * else the {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} variable, else the
     * native default. For Java-side collectors of a streamed response (the
     * client's {@code InputStream}-body send), which the native cap does not
     * cover.
     */
    static long bufferedResponseCap() {
        long applied = MAX_BUFFERED_RESPONSE_BYTES.applied;
        if (applied != Long.MIN_VALUE) {
            return applied;
        }
        long cached = defaultBufferedResponseCap;
        if (cached != Long.MIN_VALUE) {
            return cached;
        }
        long resolved = bufferedResponseCap(System::getenv);
        if (VesperaBridge.isInitialized()) {
            // The native side read the property and the variable once, when
            // the library was loaded: later changes to either do not reach
            // it, so they must not change this answer (nor cost a property
            // and an environment lookup for every streamed send).
            defaultBufferedResponseCap = resolved;
        }
        return resolved;
    }

    /** {@link #bufferedResponseCap()} once resolved after the library was loaded; {@code Long.MIN_VALUE} before. */
    private static volatile long defaultBufferedResponseCap = Long.MIN_VALUE;

    static long bufferedResponseCap(java.util.function.UnaryOperator<String> env) {
        Knob knob = MAX_BUFFERED_RESPONSE_BYTES;
        long applied = knob.applied;
        if (applied != Long.MIN_VALUE) {
            return applied;
        }
        long resolved = knob.resolve();
        if (!knob.isUnset(resolved)) {
            return knob.clamped(resolved);
        }
        long fromEnv = responseCapVariable(env);
        return fromEnv >= 0 ? fromEnv : DEFAULT_MAX_BUFFERED_RESPONSE_BYTES;
    }

    /**
     * {@code VESPERA_MAX_BUFFERED_RESPONSE_BYTES} as the native side reads it
     * (a Rust {@code usize}, trimmed), or {@code -1} when it is unset or
     * anything else: the native side then warns and uses its default.
     */
    static long responseCapVariable(java.util.function.UnaryOperator<String> env) {
        try {
            String raw = env.apply("VESPERA_MAX_BUFFERED_RESPONSE_BYTES");
            if (raw != null) {
                long unsigned = Long.parseUnsignedLong(raw.trim());
                return unsigned < 0 ? Long.MAX_VALUE : unsigned;
            }
        } catch (NumberFormatException | SecurityException ignoredLikeTheNativeSide) {
            // As if it was not there.
        }
        return -1;
    }

    private static final Knob[] ALL = {
        RUNTIME_WORKER_THREADS,
        RUNTIME_MAX_BLOCKING_THREADS,
        MAX_REQUEST_BYTES,
        MAX_STREAMING_REQUEST_BYTES,
        MAX_BUFFERED_RESPONSE_BYTES,
        DISPATCH_TIMEOUT_MILLIS,
        ASYNC_MAX_IN_FLIGHT,
        MAX_REQUEST_PRODUCERS,
        STREAMING_INLINE_PULLS,
        DEFAULT_JSON_CONTENT_TYPE,
        DIRECT_STASH_MAX_ENTRIES,
        DIRECT_STASH_MAX_BYTES,
        DIRECT_STASH_TTL_MILLIS,
    };

    /**
     * Call the native hook of the knob {@code label}. One switch, and not a
     * method reference with each knob: a JVM generates and links a class for
     * every one of those it meets, and all thirteen are met on every start.
     */
    static boolean handOver(String label, long value) {
        return switch (label) {
            case "runtime.workerThreads" -> VesperaBridge.configureRuntime0(toInt(value));
            case "runtime.maxBlockingThreads" -> VesperaBridge.configureMaxBlockingThreads0(toInt(value));
            case "limits.maxRequestBytes" -> VesperaBridge.configureMaxRequestBytes0(value);
            case "limits.maxStreamingRequestBytes" -> VesperaBridge.configureMaxStreamingRequestBytes0(value);
            case "limits.maxBufferedResponseBytes" -> VesperaBridge.configureMaxBufferedResponseBytes0(value);
            case "dispatch.timeoutMillis" -> VesperaBridge.configureDispatchTimeout0(value);
            case "async.maxInFlight" -> VesperaBridge.configureAsyncMaxInFlight0(toInt(value));
            case "streaming.maxRequestProducers" -> configureMaxRequestProducers0(value);
            case "streaming.inlinePulls" -> configureStreamingInlinePulls0(toInt(value));
            case "request.defaultJsonContentType" -> configureDefaultJsonContentType0(value != 0);
            case "direct.stash.maxEntries" -> configureDirectStashMaxEntries0(value);
            case "direct.stash.maxBytes" -> configureDirectStashMaxBytes0(value);
            case "direct.stash.ttlMillis" -> configureDirectStashTtlMillis0(value);
            default -> throw new IllegalArgumentException(label);
        };
    }

    private static volatile Integer pendingChunkBytes = null;
    private static volatile Integer pendingChannelCapacity = null;

    /** Apply every knob right after the native library loaded. */
    static void applyAfterLoad() {
        int chunkBytes = pendingOrProperty(pendingChunkBytes, "vespera.streaming.chunkBytes");
        int channelCapacity = pendingOrProperty(pendingChannelCapacity, "vespera.streaming.channelCapacity");
        if (chunkBytes > 0 || channelCapacity > 0) {
            configureStreamingIfSupported(chunkBytes, channelCapacity, null);
        }
        for (Knob knob : ALL) {
            knob.applyResolved();
        }
        // Every runtime knob is applied: start the runtime if cron jobs wait.
        startRuntimeIfNeeded();
    }

    static boolean startRuntimeIfNeeded() {
        try {
            return startRuntime0();
        } catch (UnsatisfiedLinkError olderNativeLibrary) {
            return false;
        }
    }

    static boolean setStreaming(int chunkBytes, int channelCapacity, boolean nativeLoaded) {
        if (!nativeLoaded) {
            pendingChunkBytes = chunkBytes;
            pendingChannelCapacity = channelCapacity;
            return true;
        }
        return configureStreamingIfSupported(chunkBytes, channelCapacity, null);
    }

    /** @param configurator the native side of a test, {@code null} for the real one */
    static boolean configureStreamingIfSupported(
            int chunkBytes, int channelCapacity, StreamingConfigurator configurator) {
        try {
            boolean applied = configurator == null
                    ? VesperaBridge.configureStreaming0(chunkBytes, channelCapacity)
                    : configurator.configure(chunkBytes, channelCapacity);
            if (!applied) {
                warnNotApplied(streamingRequest(chunkBytes, channelCapacity));
                return false;
            }
            // Values <= 0 leave the setting untouched.
            if (chunkBytes > 0) {
                warnIfClamped("streaming.chunkBytes", "vespera.streaming.chunkBytes", chunkBytes,
                        Math.max(4 << 10, Math.min(8 << 20, chunkBytes)), 4 << 10, 8 << 20);
            }
            if (channelCapacity > 0) {
                warnIfClamped("streaming.channelCapacity", "vespera.streaming.channelCapacity", channelCapacity,
                        Math.min(1024, channelCapacity), 1, 1024);
            }
            return true;
        } catch (UnsatisfiedLinkError olderNativeLibrary) {
            // Pre-0.2 native libraries don't export configureStreaming0;
            // streaming config then falls back to env vars / defaults.
            if (chunkBytes > 0 || channelCapacity > 0) {
                warnUnsupported(streamingRequest(chunkBytes, channelCapacity));
            }
            return false;
        }
    }

    private static String streamingRequest(int chunkBytes, int channelCapacity) {
        return "streaming.chunkBytes=" + chunkBytes + ", streaming.channelCapacity=" + channelCapacity;
    }

    /** The pending {@code {chunkBytes, channelCapacity}} (tests), {@code null} when none. */
    static int[] pendingStreamingForTest() {
        Integer chunk = pendingChunkBytes;
        Integer capacity = pendingChannelCapacity;
        return chunk == null || capacity == null ? null : new int[] {chunk, capacity};
    }

    static void clearPendingStreamingForTest() {
        pendingChunkBytes = null;
        pendingChannelCapacity = null;
    }

    static int pendingOrProperty(Integer pendingValue, String propertyName) {
        return pendingValue != null ? pendingValue : toInt(longProperty(propertyName, 0));
    }

    /**
     * The system property {@code name} as a {@code long}, else {@code fallback}.
     * Unlike {@code Long.getLong} a malformed value ({@code 64MiB},
     * {@code 1_000}) is not silently ignored: it logs a WARNING naming the
     * property, then falls back.
     */
    static long longProperty(String name, long fallback) {
        String raw;
        try {
            raw = System.getProperty(name);
        } catch (SecurityException denied) {
            return fallback;
        }
        if (raw == null) {
            return fallback;
        }
        try {
            return parseIntegerProperty(raw.trim());
        } catch (NumberFormatException malformed) {
            BridgeLog.LOG.log(Level.WARNING, "vespera: ignoring system property " + name + "='" + raw
                    + "': not an integer; falling back to the default");
            return fallback;
        }
    }

    /**
     * A decimal integer, or hexadecimal with a {@code 0x} / {@code #} prefix
     * (the forms {@code Long.getLong} accepts, minus its octal reading). A
     * leading zero is decimal: {@code Long.decode("0100")} would be 64, which
     * a zero-padded {@code 0100} limit must not silently become. An optional
     * sign applies to either form.
     */
    static long parseIntegerProperty(String text) {
        String sign = "";
        String digits = text;
        if (digits.startsWith("-") || digits.startsWith("+")) {
            sign = digits.substring(0, 1);
            digits = digits.substring(1);
        }
        int radix = 10;
        if (digits.startsWith("0x") || digits.startsWith("0X")) {
            radix = 16;
            digits = digits.substring(2);
        } else if (digits.startsWith("#")) {
            radix = 16;
            digits = digits.substring(1);
        }
        if (digits.startsWith("-") || digits.startsWith("+")) {
            throw new NumberFormatException("sign after the radix prefix: " + text);
        }
        return Long.parseLong(sign + digits, radix);
    }

    /**
     * The boolean system property {@code name} as {@code 1} ({@code true},
     * {@code yes}, {@code on}, {@code 1}) / {@code 0} ({@code false}, {@code no},
     * {@code off}, {@code 0}), case-insensitive, else {@code fallback}.  A
     * malformed value ({@code yes please}) logs a WARNING naming the property,
     * then falls back.
     */
    static long booleanProperty(String name, long fallback) {
        String raw;
        try {
            raw = System.getProperty(name);
        } catch (SecurityException denied) {
            return fallback;
        }
        if (raw == null) {
            return fallback;
        }
        switch (raw.trim().toLowerCase(java.util.Locale.ROOT)) {
            case "true", "yes", "on", "1":
                return 1;
            case "false", "no", "off", "0":
                return 0;
            default:
                BridgeLog.LOG.log(Level.WARNING, "vespera: ignoring system property " + name + "='" + raw
                        + "': not true or false; falling back to the default");
                return fallback;
        }
    }

    static int toInt(long value) {
        return (int) Math.max(Integer.MIN_VALUE, Math.min(Integer.MAX_VALUE, value));
    }

    /** The native side clamps without a word: name the value in effect. */
    private static void warnIfClamped(
            String label, String property, long value, long effective, long min, long max) {
        if (effective != value) {
            BridgeLog.LOG.log(Level.WARNING, "vespera: " + label + "=" + value + " is outside the"
                    + " supported range " + min + ".." + max + "; " + effective
                    + " is used instead (system property " + property + ")");
        }
    }

    private static void warnNotApplied(String requested) {
        BridgeLog.LOG.log(Level.WARNING, "vespera: " + requested + " was not applied: the setting "
                + "is already fixed for this process (configure it before "
                + "VesperaBridge.init / the first dispatch)");
    }

    private static void warnUnsupported(String requested) {
        BridgeLog.LOG.log(Level.WARNING, "vespera: " + requested + " ignored: the loaded native "
                + "library does not support this setting (upgrade the Rust side)");
    }
}
