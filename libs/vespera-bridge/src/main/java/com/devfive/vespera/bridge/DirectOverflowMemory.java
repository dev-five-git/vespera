package com.devfive.vespera.bridge;

import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLongArray;

/**
 * Remembers which {@code (app, method, path)} targets have overflowed
 * the pooled DIRECT response buffer, so the proxy can skip DIRECT and stream
 * those targets directly on subsequent requests.
 *
 * <p>Without this, a known-large (e.g. download) route routed to
 * {@link DispatchMode#DIRECT} pays the overflow on <em>every</em> request: the
 * handler runs once, but its whole response is first held on the Rust side
 * (the overflow stash) and only then streamed to the client &mdash; a full
 * buffered copy plus an extra stash round-trip, instead of chunk-by-chunk
 * streaming.  (With a native library that hands back no stash entry the
 * fallback even re-runs the handler through response streaming.) After the
 * first overflow this memory downgrades the route to
 * {@link DispatchMode#STREAMING} up front.
 *
 * <p>Thread-safe, bounded and allocation-free per request: a target is
 * remembered as a 64-bit hash of {@code (app, method, path)} in a fixed
 * open-addressing {@code long} table (twice the entry cap, so a probe always
 * ends at a free slot), never as the path string itself &mdash; long URIs
 * retain nothing. Two targets whose hashes collide share an entry: the cost is
 * that the second one is streamed instead of served by DIRECT, which is
 * always correct (STREAMING serves any response). {@link #shouldAvoidDirect}
 * is a single volatile read until the first overflow is recorded, so apps
 * that never overflow DIRECT &mdash; the steady state &mdash; pay no
 * per-request cost. When the entry cap is reached the table is cleared
 * wholesale; a re-learn then costs at most one extra overflow per affected
 * route.
 */
final class DirectOverflowMemory {

    static final int DEFAULT_MAX_ENTRIES = 1024;

    /** Marks a free slot; a target hashing to it is stored as {@link #ZERO_HASH}. */
    private static final long EMPTY = 0L;
    private static final long ZERO_HASH = 1L;
    /** {@code "_default"}: a blank or {@code null} app name means the default app. */
    private static final String DEFAULT_APP = "_default";

    private final int maxEntries;
    /** Allocated on the first recorded overflow (an app that never overflows holds none). */
    private volatile AtomicLongArray table;
    private final int mask;
    private final AtomicInteger entries = new AtomicInteger();

    // Hot-path guard: a single volatile read. Stays false (zero lookups) until
    // the first overflow is recorded; once true it never resets, because an app
    // with oversized DIRECT responses pays the cheap probe from then on.
    private volatile boolean hasEntries = false;

    DirectOverflowMemory() {
        this(DEFAULT_MAX_ENTRIES);
    }

    DirectOverflowMemory(int maxEntries) {
        this.maxEntries = Math.max(1, maxEntries);
        // A power of two of at least twice the cap: the load factor stays <= 1/2.
        int capacity = Integer.highestOneBit(Math.max(2, this.maxEntries * 2 - 1)) << 1;
        this.mask = capacity - 1;
    }

    /**
     * Whether a recorded DIRECT overflow (or a hash collision with one) makes
     * this target stream up front. The query string is not part of the target.
     */
    boolean shouldAvoidDirect(String appName, String method, String path, String query) {
        if (!hasEntries) {
            return false;
        }
        // Written before hasEntries: non-null once the guard is passed.
        return contains(table, hash(appName, method, path));
    }

    boolean shouldAvoidDirect(String method, String path) {
        return shouldAvoidDirect(null, method, path, null);
    }

    /** Remember that this target overflowed (the query string is ignored). */
    void recordOverflow(String appName, String method, String path, String query) {
        AtomicLongArray slots = slots();
        long hash = hash(appName, method, path);
        if (!contains(slots, hash)) {
            if (entries.get() >= maxEntries) {
                for (int slot = 0; slot <= mask; slot++) {
                    slots.set(slot, EMPTY);
                }
                entries.set(0);
            }
            int capacity = mask + 1;
            for (int i = 0, slot = (int) hash & mask; i < capacity; i++, slot = (slot + 1) & mask) {
                long stored = slots.get(slot);
                if (stored == hash) {
                    break;
                }
                if (stored == EMPTY && slots.compareAndSet(slot, EMPTY, hash)) {
                    entries.incrementAndGet();
                    break;
                }
            }
        }
        hasEntries = true;
    }

    void recordOverflow(String method, String path) {
        recordOverflow(null, method, path, null);
    }

    private AtomicLongArray slots() {
        AtomicLongArray slots = table;
        if (slots == null) {
            synchronized (this) {
                slots = table;
                if (slots == null) {
                    slots = new AtomicLongArray(mask + 1);
                    table = slots;
                }
            }
        }
        return slots;
    }

    private boolean contains(AtomicLongArray slots, long hash) {
        int capacity = mask + 1;
        for (int i = 0, slot = (int) hash & mask; i < capacity; i++, slot = (slot + 1) & mask) {
            long stored = slots.get(slot);
            if (stored == hash) {
                return true;
            }
            if (stored == EMPTY) {
                return false;
            }
        }
        return false;
    }

    /** Remembered targets (racy under concurrent writes; for tests). */
    int size() {
        AtomicLongArray slots = table;
        int count = 0;
        for (int slot = 0; slots != null && slot <= mask; slot++) {
            if (slots.get(slot) != EMPTY) {
                count++;
            }
        }
        return count;
    }

    /** Table slots: fixed at construction, whatever is recorded (for tests). */
    int capacity() {
        return mask + 1;
    }

    /** Whether the table was allocated (it is on the first recorded overflow; for tests). */
    boolean allocated() {
        return table != null;
    }

    /**
     * 64-bit hash of {@code (app, method, path)}: FNV-1a over the path's
     * characters (the path string is fresh per request, so its cached
     * {@code hashCode} would be computed anyway) mixed with the app and method
     * {@code hashCode}s, then a murmur3 finalizer. Never {@link #EMPTY}.
     * Package-private so tests can probe collisions.
     */
    static long hash(String appName, String method, String path) {
        String app = appName == null || appName.isBlank() ? DEFAULT_APP : appName;
        long h = 0xcbf29ce484222325L;
        for (int i = 0, n = path.length(); i < n; i++) {
            h = (h ^ path.charAt(i)) * 0x100000001b3L;
        }
        h ^= ((long) app.hashCode() << 32) ^ (method.hashCode() & 0xffffffffL);
        h = mix(h);
        return h == EMPTY ? ZERO_HASH : h;
    }

    private static long mix(long h) {
        h ^= h >>> 33;
        h *= 0xff51afd7ed558ccdL;
        h ^= h >>> 33;
        h *= 0xc4ceb9fe1a85ec53L;
        h ^= h >>> 33;
        return h;
    }
}
