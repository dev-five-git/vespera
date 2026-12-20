package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import static org.junit.jupiter.api.Assertions.assertNotEquals;
import org.junit.jupiter.api.Test;

/**
 * C-1 adaptive DIRECT-overflow avoidance: a route that overflowed the pooled
 * direct buffer once is streamed up front thereafter, so a known-large
 * (download) route dispatches ONCE instead of paying the
 * DIRECT-overflow-then-stream double dispatch on every request.
 */
class DirectOverflowMemoryTest {

    @Test
    void emptyMemoryNeverAvoidsDirect() {
        // The hot-path guard: until something overflows, shouldAvoidDirect is a
        // single volatile read that returns false — non-overflowing apps pay
        // nothing per DIRECT request.
        DirectOverflowMemory mem = new DirectOverflowMemory();
        assertFalse(mem.shouldAvoidDirect("GET", "/anything"));
        assertEquals(0, mem.size());
    }

    @Test
    void recordedRouteAvoidsDirectExactlyForThatMethodAndPath() {
        DirectOverflowMemory mem = new DirectOverflowMemory();
        mem.recordOverflow("GET", "/big");

        assertTrue(mem.shouldAvoidDirect("GET", "/big"));
        // A distinct path or method must NOT be downgraded.
        assertFalse(mem.shouldAvoidDirect("GET", "/small"));
        assertFalse(mem.shouldAvoidDirect("POST", "/big"));
        assertEquals(1, mem.size());
    }

    @Test
    void queryStringDoesNotBustOverflowMemoryKey() {
        DirectOverflowMemory mem = new DirectOverflowMemory();
        mem.recordOverflow(null, "GET", "/big", "cacheBust=1");

        assertTrue(mem.shouldAvoidDirect(null, "GET", "/big", "cacheBust=2"));
        assertFalse(mem.shouldAvoidDirect("admin", "GET", "/big", "cacheBust=2"));
    }

    @Test
    void reachingTheCapClearsWholesaleThenKeepsLearning() {
        DirectOverflowMemory mem = new DirectOverflowMemory(2);
        mem.recordOverflow("GET", "/a");
        mem.recordOverflow("GET", "/b");
        assertEquals(2, mem.size());
        assertTrue(mem.shouldAvoidDirect("GET", "/a"));

        // Third insert hits the cap (size >= 2) → wholesale clear, then add.
        mem.recordOverflow("GET", "/c");
        assertEquals(1, mem.size());
        assertTrue(mem.shouldAvoidDirect("GET", "/c"));
        // The cleared entries are forgotten (re-learn on their next overflow).
        assertFalse(mem.shouldAvoidDirect("GET", "/a"));
        assertFalse(mem.shouldAvoidDirect("GET", "/b"));
    }

    @Test
    void zeroCapKeepsOnlyTheLatestRouteAndBlankAppMeansDefault() {
        // A zero cap behaves as a cap of one: each insert past it clears the set.
        DirectOverflowMemory mem = new DirectOverflowMemory(0);
        mem.recordOverflow("", "GET", "/same", "ignored=1");
        mem.recordOverflow("   ", "GET", "/same", "ignored=2");

        assertEquals(1, mem.size());
        assertTrue(mem.shouldAvoidDirect(null, "GET", "/same", null));

        mem.recordOverflow("admin", "GET", "/other", null);
        assertEquals(1, mem.size());
        assertTrue(mem.shouldAvoidDirect("admin", "GET", "/other", null));
        assertFalse(mem.shouldAvoidDirect(null, "GET", "/same", null));
    }

    @Test
    void hashNormalisesBlankAppsAndSeparatesEveryField() {
        long key = DirectOverflowMemory.hash(null, "GET", "/items");
        assertEquals(key, DirectOverflowMemory.hash(" ", "GET", "/items"));
        assertEquals(key, DirectOverflowMemory.hash("_default", "GET", "/items"));
        assertNotEquals(key, DirectOverflowMemory.hash("admin", "GET", "/items"));
        assertNotEquals(key, DirectOverflowMemory.hash(null, "POST", "/items"));
        assertNotEquals(key, DirectOverflowMemory.hash(null, "GET", "/other"));
        assertNotEquals(0L, key, "0 marks a free slot");
    }

    @Test
    void tableIsAllocatedOnFirstOverflowAndNeverGrows() {
        DirectOverflowMemory mem = new DirectOverflowMemory(4);
        assertFalse(mem.allocated(), "an app that never overflows holds no table");
        assertEquals(8, mem.capacity());
        for (int i = 0; i < 1_000; i++) {
            mem.recordOverflow("GET", "/route/" + i);
            assertTrue(mem.size() <= 4, "bounded by the entry cap");
        }
        assertEquals(8, mem.capacity(), "fixed size: a path is never retained");
        // The latest route is always remembered after an eviction round.
        assertTrue(mem.shouldAvoidDirect("GET", "/route/999"));
        // Re-recording a known route neither grows nor clears the table.
        int before = mem.size();
        mem.recordOverflow("GET", "/route/999");
        assertEquals(before, mem.size());
    }

    @Test
    void defaultCapUsesTwiceTheCapInSlotsAndKeepsEveryRouteUpToIt() {
        DirectOverflowMemory mem = new DirectOverflowMemory();
        assertEquals(2 * DirectOverflowMemory.DEFAULT_MAX_ENTRIES, mem.capacity());
        for (int i = 0; i < DirectOverflowMemory.DEFAULT_MAX_ENTRIES; i++) {
            mem.recordOverflow("GET", "/r" + i);
        }
        assertEquals(DirectOverflowMemory.DEFAULT_MAX_ENTRIES, mem.size());
        for (int i = 0; i < DirectOverflowMemory.DEFAULT_MAX_ENTRIES; i++) {
            assertTrue(mem.shouldAvoidDirect("GET", "/r" + i));
        }
        assertFalse(mem.shouldAvoidDirect("GET", "/never-overflowed"));
    }

    /**
     * A tiny table makes every route probe the same few slots; only an exact
     * 64-bit hash match counts as remembered. (A genuine 64-bit collision would
     * only stream the colliding route, which STREAMING always serves correctly.)
     */
    @Test
    void sharedSlotsDoNotConfuseRoutesWithDifferentHashes() {
        DirectOverflowMemory mem = new DirectOverflowMemory(1);
        assertEquals(4, mem.capacity());
        mem.recordOverflow("GET", "/a");
        // Most other routes probe the same few slots, but match only on the full hash.
        for (int i = 0; i < 200; i++) {
            assertFalse(mem.shouldAvoidDirect("GET", "/b" + i));
        }
        assertTrue(mem.shouldAvoidDirect("GET", "/a"));
    }
}
