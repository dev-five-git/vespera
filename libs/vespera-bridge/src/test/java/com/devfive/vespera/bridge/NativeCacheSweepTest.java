package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.LoaderTestSupport.deleteTree;
import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.io.BufferedReader;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.UserPrincipal;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/**
 * {@link NativeCacheSweep}: content-addressed cache directories nothing used for the configured
 * time are removed, and never one a JVM has claimed, another user's, or anything else.
 * Time is a parameter everywhere: {@link #NOW} and file modification times set by the test.
 */
class NativeCacheSweepTest {

    private static final long DAY = 24L * 60 * 60 * 1000;
    private static final long UNUSED = 30 * DAY;
    private static final long NOW = System.currentTimeMillis();
    private static final FileTime LONG_AGO = FileTime.fromMillis(NOW - UNUSED - DAY);
    private static final FileTime RECENT = FileTime.fromMillis(NOW - UNUSED + DAY);
    private static final byte[] LIB = "pretend cdylib".getBytes(StandardCharsets.UTF_8);

    private static final UserPrincipal SOMEONE_ELSE = () -> "someone-else";

    private Path base;
    private UserPrincipal me;

    @BeforeEach
    void setUp() throws IOException {
        base = Files.createTempDirectory("vespera-cache-sweep-").toRealPath();
        me = VesperaNativeLoader.currentUser();
    }

    @AfterEach
    void tearDown() throws IOException {
        try (var dirs = Files.list(base)) {
            dirs.forEach(NativeCacheSweep::release);
        }
        deleteTree(base);
    }

    private static boolean windows() {
        return System.getProperty("os.name", "").toLowerCase(java.util.Locale.ROOT).contains("win");
    }

    /** A cache directory holding a library, everything last modified at {@code time}. */
    private Path cacheDir(String hash16, FileTime time) throws IOException {
        Path dir = Files.createDirectory(base.resolve("vespera-native-" + hash16));
        Files.write(dir.resolve("demo.dll"), LIB);
        age(dir, time);
        return dir;
    }

    private static void age(Path dir, FileTime time) throws IOException {
        try (var entries = Files.list(dir)) {
            for (Path entry : entries.toList()) {
                Files.setLastModifiedTime(entry, time);
            }
        }
        Files.setLastModifiedTime(dir, time);
    }

    private int sweep(long now) {
        return NativeCacheSweep.sweepUnused(base, now, me, UNUSED);
    }

    @Test
    void removesOnlyCacheDirectoriesNothingUsedForTheConfiguredTime() throws IOException {
        Path unused = cacheDir("00000000000000aa", LONG_AGO);
        Path recent = cacheDir("00000000000000bb", RECENT);
        // Extracted long ago, loaded recently: the marker carries the last use.
        Path usedRecently = cacheDir("00000000000000cc", LONG_AGO);
        Files.createFile(usedRecently.resolve(NativeCacheSweep.IN_USE_FILE));
        age(usedRecently, LONG_AGO);
        Files.setLastModifiedTime(usedRecently.resolve(NativeCacheSweep.IN_USE_FILE), RECENT);
        // An empty directory a stale sidecar left behind, and one with an interrupted copy.
        Path empty = Files.createDirectory(base.resolve("vespera-native-00000000000000dd"));
        Files.setLastModifiedTime(empty, LONG_AGO);
        Path interrupted = cacheDir("00000000000000ee", LONG_AGO);
        Files.write(interrupted.resolve("demo.dll.123.tmp"), LIB);
        age(interrupted, LONG_AGO);
        // Not cache directories: never candidates, however old.
        Path fresh = Files.createDirectory(base.resolve("vespera-native-fresh-1234"));
        Path upper = Files.createDirectory(base.resolve("vespera-native-00000000000000AB"));
        Path other = Files.createDirectory(base.resolve("something-else"));
        Path file = Files.write(base.resolve("vespera-native-00000000000000ff"), LIB);
        for (Path kept : new Path[] {fresh, upper, other, file}) {
            Files.setLastModifiedTime(kept, LONG_AGO);
        }

        assertEquals(3, sweep(NOW));

        assertFalse(Files.exists(unused));
        assertFalse(Files.exists(empty));
        assertFalse(Files.exists(interrupted));
        assertArrayEquals(LIB, Files.readAllBytes(recent.resolve("demo.dll")));
        assertArrayEquals(LIB, Files.readAllBytes(usedRecently.resolve("demo.dll")));
        for (Path kept : new Path[] {fresh, upper, other, file}) {
            assertTrue(Files.exists(kept), kept.toString());
        }
        assertTrue(Files.exists(base.resolve(NativeCacheSweep.GATE_FILE)), "the gate file stays");

        // The clock moves on: what was recent is unused now.
        assertEquals(2, sweep(NOW + 2 * DAY));
        assertFalse(Files.exists(recent));
        assertFalse(Files.exists(usedRecently));
        assertEquals(0, sweep(NOW + 2 * DAY));
    }

    @Test
    void aDirectoryThisJvmClaimedIsNeverRemoved() throws IOException {
        Path dir = cacheDir("0000000000000011", LONG_AGO);
        // Claimed "long ago": only the lock says it is in use, not its age.
        assertTrue(NativeCacheSweep.hold(dir, LONG_AGO.toMillis()));
        assertTrue(NativeCacheSweep.heldByThisJvm(dir));
        assertEquals("true", System.getProperty(NativeCacheSweep.JVM_HELD_PREFIX + dir));
        age(dir, LONG_AGO);

        assertEquals(0, sweep(NOW));
        assertEquals(0, sweep(NOW + 365 * DAY));
        assertArrayEquals(LIB, Files.readAllBytes(dir.resolve("demo.dll")));

        NativeCacheSweep.release(dir);
        assertEquals(null, System.getProperty(NativeCacheSweep.JVM_HELD_PREFIX + dir));
        assertEquals(1, sweep(NOW));
        assertFalse(Files.exists(dir));
    }

    @Test
    void holdStampsTheLastUse() throws IOException {
        Path dir = cacheDir("0000000000000012", LONG_AGO);
        assertTrue(NativeCacheSweep.hold(dir, NOW - 5_000));
        Path marker = dir.resolve(NativeCacheSweep.IN_USE_FILE);
        assertEquals((NOW - 5_000) / 1000, Files.getLastModifiedTime(marker).toMillis() / 1000);
        // A second load in the same JVM refreshes it.
        assertTrue(NativeCacheSweep.hold(dir, NOW));
        assertEquals(NOW / 1000, Files.getLastModifiedTime(marker).toMillis() / 1000);
        // A directory that does not exist cannot be held, and nothing is thrown.
        assertFalse(NativeCacheSweep.hold(base.resolve("vespera-native-0000000000000013"), NOW));
    }

    /**
     * Another class loader of this JVM loaded the library (its copy of the class holds the
     * lock): the directory is in use, and no second channel is opened on its marker, since
     * closing one would drop the other loader's lock on POSIX.
     */
    @Test
    void aDirectoryAnotherClassLoaderOfThisJvmHoldsIsOnlyTouched() throws IOException {
        Path dir = cacheDir("0000000000000014", LONG_AGO);
        String key = NativeCacheSweep.JVM_HELD_PREFIX + dir;
        System.setProperty(key, "true");
        try {
            assertTrue(NativeCacheSweep.heldByThisJvm(dir));
            assertTrue(NativeCacheSweep.hold(dir, NOW));
            assertFalse(Files.exists(dir.resolve(NativeCacheSweep.IN_USE_FILE)), "no channel of our own");
            assertEquals(0, sweep(NOW + 365 * DAY));
            // Releasing what this class never held leaves the other loader's record alone.
            NativeCacheSweep.release(dir);
            assertEquals("true", System.getProperty(key));
        } finally {
            System.clearProperty(key);
        }
        assertFalse(NativeCacheSweep.heldByThisJvm(dir));
        age(dir, LONG_AGO);
        assertEquals(1, sweep(NOW));
    }

    /** The lock is what other JVMs see: a real second JVM holds the directory. */
    @Test
    void aDirectoryAnotherJvmHasLoadedIsNeverRemoved() throws Exception {
        Path dir = cacheDir("0000000000000021", LONG_AGO);
        String classpath = codeSource(NativeCacheSweep.class) + File.pathSeparator
                + codeSource(NativeCacheHolderMain.class);
        ProcessBuilder builder = new ProcessBuilder(
                Path.of(System.getProperty("java.home"), "bin", "java").toString(), "-cp", classpath,
                NativeCacheHolderMain.class.getName(), dir.toString(), Long.toString(LONG_AGO.toMillis()))
                .redirectErrorStream(true);
        // A JVM that is given options this way says so in its first line of output.
        builder.environment().remove("JAVA_TOOL_OPTIONS");
        Process child = builder.start();
        try {
            BufferedReader out = new BufferedReader(new InputStreamReader(child.getInputStream()));
            assertEquals("held", out.readLine());
            age(dir, LONG_AGO);

            assertEquals(0, sweep(NOW), "the other JVM holds the lock");
            assertArrayEquals(LIB, Files.readAllBytes(dir.resolve("demo.dll")));
            assertTrue(Files.exists(dir.resolve(NativeCacheSweep.IN_USE_FILE)));

            child.getOutputStream().close();
            assertTrue(child.waitFor(30, TimeUnit.SECONDS));
            assertEquals(1, sweep(NOW), "its exit released the lock");
            assertFalse(Files.exists(dir));
        } finally {
            child.destroyForcibly();
        }
    }

    private static String codeSource(Class<?> type) throws Exception {
        return Path.of(type.getProtectionDomain().getCodeSource().getLocation().toURI()).toString();
    }

    /** Windows: a library some process has loaded cannot be deleted, and then nothing else is. */
    @Test
    void aLibraryThatCannotBeDeletedKeepsItsWholeDirectory() throws IOException {
        assumeTrue(windows(), "an open file is deletable elsewhere");
        Path dir = cacheDir("0000000000000031", LONG_AGO);
        Files.write(dir.resolve("demo.dll.9.tmp"), LIB);
        age(dir, LONG_AGO);
        // java.io opens without FILE_SHARE_DELETE, like the loader of a DLL.
        try (FileInputStream loaded = new FileInputStream(dir.resolve("demo.dll").toFile())) {
            assertEquals(0, sweep(NOW));
            assertTrue(Files.exists(dir.resolve("demo.dll")));
            assertTrue(Files.exists(dir.resolve("demo.dll.9.tmp")), "leftovers go only after the library");
        }
    }

    @Test
    void anotherUsersOrUnexpectedContentIsLeftAlone() throws IOException {
        Path dir = cacheDir("0000000000000041", LONG_AGO);
        assertEquals(0, NativeCacheSweep.sweepUnused(base, NOW, SOMEONE_ELSE, UNUSED));
        assertTrue(Files.exists(dir.resolve("demo.dll")));

        // A subdirectory is not something the loader ever creates: hands off.
        Path odd = cacheDir("0000000000000042", LONG_AGO);
        Files.createDirectory(odd.resolve("nested"));
        age(odd, LONG_AGO);
        Files.delete(dir.resolve("demo.dll"));
        Files.delete(dir);
        assertEquals(0, sweep(NOW));
        assertTrue(Files.exists(odd.resolve("demo.dll")));
    }

    @Test
    void aLinkNamedLikeACacheDirectoryIsNeverFollowed() throws IOException {
        Path victim = Files.createDirectory(base.resolve("victim"));
        Files.write(victim.resolve("keep.txt"), LIB);
        age(victim, LONG_AGO);
        Path link = base.resolve("vespera-native-0000000000000051");
        try {
            Files.createSymbolicLink(link, victim);
        } catch (IOException | UnsupportedOperationException | SecurityException noLinks) {
            assumeTrue(false, "symbolic links unavailable: " + noLinks);
        }
        assertEquals(0, sweep(NOW));
        assertTrue(Files.exists(victim.resolve("keep.txt")));
        assertTrue(Files.isSymbolicLink(link));
        Files.delete(link);
    }

    @Test
    void nothingIsSweptWhileTheGateIsBusyOrTheSweepIsDisabled() throws IOException {
        Path dir = cacheDir("0000000000000061", LONG_AGO);
        assertEquals(0, NativeCacheSweep.sweepUnused(base, NOW, me, 0), "disabled");
        // A claim in progress holds the gate (here: this JVM, where a second lock overlaps).
        try (FileChannel gate = FileChannel.open(base.resolve(NativeCacheSweep.GATE_FILE),
                StandardOpenOption.CREATE, StandardOpenOption.READ, StandardOpenOption.WRITE);
             FileLock claim = gate.lock(0, Long.MAX_VALUE, true)) {
            assertNotNull(claim);
            assertEquals(0, sweep(NOW));
        }
        assertTrue(Files.exists(dir));
        // A base that does not exist is nothing to sweep.
        assertEquals(0, NativeCacheSweep.sweepUnused(base.resolve("absent"), NOW, me, UNUSED));
        assertEquals(1, sweep(NOW));
    }

    @Test
    void claimHoldsTheDirectoryAndExtractsAgainWhenASweepRemovedTheLibrary() throws Exception {
        VesperaNativeLoader.Extracted first = VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll",
                base, () -> new ByteArrayInputStream(LIB));
        AtomicInteger again = new AtomicInteger();
        NativeCacheSweep.Extractor reExtract = () -> {
            again.incrementAndGet();
            return VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(LIB));
        };
        Path dir = first.library().getParent();

        // A sweep (of another JVM) removed the directory between the extraction and the claim.
        age(dir, LONG_AGO);
        assertEquals(1, sweep(NOW));
        assertFalse(Files.exists(first.library()));

        VesperaNativeLoader.Extracted claimed = NativeCacheSweep.claim(first, reExtract, NOW);
        assertEquals(1, again.get());
        assertEquals(first.library(), claimed.library());
        assertArrayEquals(LIB, Files.readAllBytes(claimed.library()));
        assertTrue(NativeCacheSweep.heldByThisJvm(dir));
        assertEquals(0, sweep(NOW + 365 * DAY), "claimed: kept however long this JVM runs");

        // The ordinary case: the library is there, nothing is extracted again.
        assertSame(claimed, NativeCacheSweep.claim(claimed, reExtract, NOW));
        assertEquals(1, again.get());

        // A fresh per-JVM directory is not a cache directory: returned untouched, nothing held.
        Path freshDir = Files.createDirectory(base.resolve("vespera-native-fresh-77"));
        VesperaNativeLoader.Extracted fresh =
                new VesperaNativeLoader.Extracted(Files.write(freshDir.resolve("demo.dll"), LIB), false);
        assertSame(fresh, NativeCacheSweep.claim(fresh, reExtract, NOW));
        assertFalse(NativeCacheSweep.heldByThisJvm(freshDir));
        assertFalse(Files.exists(freshDir.resolve(NativeCacheSweep.IN_USE_FILE)));
        assertEquals(0, NativeCacheSweep.sweepUnused(fresh, NOW + 365 * DAY), "no verified base to sweep");
    }

    /**
     * The extraction runs before the gate is taken: a sweep of another JVM may
     * remove the old directory (or the temp file in it) underneath. That
     * surfaces as {@code NoSuchFileException} and is answered by extracting
     * once more, not by a failed {@code init}.
     */
    @Test
    void anExtractionASweepPulledTheDirectoryFromIsRepeatedOnce() throws Exception {
        AtomicInteger calls = new AtomicInteger();
        NativeCacheSweep.Extractor swept = () -> {
            if (calls.incrementAndGet() == 1) {
                throw new java.nio.file.NoSuchFileException(base.resolve("vespera-native-x/demo.dll.1.tmp").toString());
            }
            return VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(LIB));
        };
        VesperaNativeLoader.Extracted claimed = NativeCacheSweep.extractAndClaim(swept, NOW);
        assertEquals(2, calls.get());
        assertArrayEquals(LIB, Files.readAllBytes(claimed.library()));
        assertTrue(NativeCacheSweep.heldByThisJvm(claimed.library().getParent()));

        // Not a loop: a second miss is reported. Any other failure is not retried.
        NativeCacheSweep.Extractor gone = () -> {
            calls.incrementAndGet();
            throw new java.nio.file.NoSuchFileException("gone");
        };
        org.junit.jupiter.api.Assertions.assertThrows(java.nio.file.NoSuchFileException.class,
                () -> NativeCacheSweep.extractAndClaim(gone, NOW));
        assertEquals(4, calls.get());
        NativeCacheSweep.Extractor broken = () -> {
            calls.incrementAndGet();
            throw new IOException("disk full");
        };
        org.junit.jupiter.api.Assertions.assertThrows(IOException.class,
                () -> NativeCacheSweep.extractAndClaim(broken, NOW));
        assertEquals(5, calls.get());
    }

    /**
     * Two class loaders of one JVM (two web applications with their own
     * bridge) share the JVM's file locks: a claim must wait for a sweep the
     * other one runs instead of skipping the gate and, on POSIX, dropping that
     * sweep's locks when it closes its own channel. They share one monitor.
     */
    @Test
    void claimsAndSweepsOfOneJvmAreSerialisedAcrossClassLoaders() throws Exception {
        VesperaNativeLoader.Extracted first = VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll",
                base, () -> new ByteArrayInputStream(LIB));
        // What another class loader's copy of NativeCacheSweep would lock on.
        Object jvmGate = "com.devfive.vespera.bridge.NativeCacheSweep.gate".intern();
        java.util.concurrent.CompletableFuture<VesperaNativeLoader.Extracted> claim;
        java.util.concurrent.CompletableFuture<Integer> sweep;
        synchronized (jvmGate) {
            claim = java.util.concurrent.CompletableFuture.supplyAsync(() -> {
                try {
                    return NativeCacheSweep.claim(first, () -> first, NOW);
                } catch (IOException e) {
                    throw new java.io.UncheckedIOException(e);
                }
            });
            sweep = java.util.concurrent.CompletableFuture.supplyAsync(
                    () -> NativeCacheSweep.sweepUnused(base, NOW, me, UNUSED));
            Thread.sleep(300);
            assertFalse(claim.isDone(), "waits for the other loader's sweep");
            assertFalse(sweep.isDone(), "waits for the other loader's claim");
        }
        assertSame(first, claim.get(10, java.util.concurrent.TimeUnit.SECONDS));
        assertEquals(0, sweep.get(10, java.util.concurrent.TimeUnit.SECONDS));
        assertTrue(NativeCacheSweep.heldByThisJvm(first.library().getParent()));
    }

    @Test
    void sweepAfterALoadUsesTheBaseOfTheLoadedCopyAndTheConfiguredAge() throws Exception {
        VesperaNativeLoader.Extracted loaded = VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll",
                base, () -> new ByteArrayInputStream(LIB));
        Path unused = cacheDir("0000000000000071", LONG_AGO);
        String days = System.getProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY);
        String cleanup = System.getProperty("vespera.native.cleanupLegacy");
        try {
            System.setProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY, "0");
            assertEquals(0, NativeCacheSweep.unusedMillis());
            assertEquals(0, NativeCacheSweep.sweepUnused(loaded, NOW));
            System.setProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY, "-3");
            assertEquals(0, NativeCacheSweep.unusedMillis());
            System.setProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY, "not a number");
            assertEquals(30 * DAY, NativeCacheSweep.unusedMillis());
            System.setProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY, " 60 ");
            assertEquals(60 * DAY, NativeCacheSweep.unusedMillis());
            assertEquals(0, NativeCacheSweep.sweepUnused(loaded, NOW), "31 days unused, 60 required");
            System.clearProperty(NativeCacheSweep.UNUSED_DAYS_PROPERTY);
            assertEquals(30 * DAY, NativeCacheSweep.unusedMillis());

            System.setProperty("vespera.native.cleanupLegacy", "false");
            assertEquals(0, NativeCacheSweep.sweepUnused(loaded, NOW));
            System.clearProperty("vespera.native.cleanupLegacy");

            assertEquals(1, NativeCacheSweep.sweepUnused(loaded, NOW));
            assertFalse(Files.exists(unused));
            assertTrue(Files.exists(loaded.library()), "the copy just extracted is recent");
        } finally {
            restore(NativeCacheSweep.UNUSED_DAYS_PROPERTY, days);
            restore("vespera.native.cleanupLegacy", cleanup);
        }
    }

    private static void restore(String name, String value) {
        if (value == null) {
            System.clearProperty(name);
        } else {
            System.setProperty(name, value);
        }
    }

    /** L4(d): the start-up cleanup runs on its own daemon thread and can neither block nor fail the caller. */
    @Test
    void startUpCleanupRunsOffTheCallingThread() throws Exception {
        CountDownLatch release = new CountDownLatch(1);
        AtomicReference<Thread> ranOn = new AtomicReference<>();
        Thread thread = NativeExtractionSweep.startBackground(() -> {
            ranOn.set(Thread.currentThread());
            try {
                release.await();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            throw new IllegalStateException("a failing cleanup");
        });
        // Returned while the cleanup is still blocked: init does not wait for it.
        assertNotNull(thread);
        assertTrue(thread.isAlive());
        assertTrue(thread.isDaemon());
        assertEquals(Thread.MIN_PRIORITY, thread.getPriority());
        assertEquals(NativeExtractionSweep.THREAD_NAME, thread.getName());
        AtomicReference<Throwable> uncaught = new AtomicReference<>();
        thread.setUncaughtExceptionHandler((t, e) -> uncaught.set(e));
        release.countDown();
        thread.join(30_000);
        assertFalse(thread.isAlive());
        assertSame(thread, ranOn.get());
        assertEquals(null, uncaught.get(), "the failure ends on the cleanup thread, unreported");
    }

    @Test
    void cleanupAfterLoadSweepsTheCacheEvenWhenTheTempDirectoryIsUnusable() throws Exception {
        VesperaNativeLoader.Extracted loaded = VesperaNativeLoader.extractCopy("native/x/demo.dll", "demo.dll",
                base, () -> new ByteArrayInputStream(LIB));
        Path unused = cacheDir("0000000000000081", LONG_AGO);
        // An invalid path and a missing property (null) must not throw.
        NativeExtractionSweep.cleanupAfterLoad("\u0000", loaded, NOW - 365 * DAY);
        NativeExtractionSweep.cleanupAfterLoad(null, loaded, NOW - 365 * DAY);
        assertTrue(Files.exists(unused), "not unused at that time");

        Thread thread = NativeExtractionSweep.startBackground(
                () -> NativeExtractionSweep.cleanupAfterLoad(base.resolve("no-such-tmp").toString(), loaded, NOW));
        assertNotNull(thread);
        thread.join(30_000);
        assertFalse(Files.exists(unused));
        assertTrue(Files.exists(loaded.library()));
    }
}
