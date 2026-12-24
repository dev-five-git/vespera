package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.file.DirectoryIteratorException;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.UserPrincipal;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * Keeps the content-addressed extraction cache of {@link VesperaNativeLoader}
 * from growing without bound: every distinct build of the native library gets
 * its own {@code <base>/vespera-native-<sha256 prefix>} directory, and nothing
 * else ever removed one.
 *
 * <p><strong>In use.</strong> A JVM that loads a library from a cache directory
 * {@linkplain #claim claims} it first: it creates {@value #IN_USE_FILE} there,
 * sets that file's modification time to now (the directory's "last used"
 * time) and holds a shared file lock on it until the JVM exits (or the class
 * loader that claimed it is unloaded: its channel goes with it, and from then
 * on only the "last used" time protects the directory, for
 * {@value #UNUSED_DAYS_PROPERTY} days after the last load from it).
 *
 * <p><strong>Unused.</strong> {@link #sweepUnused} removes a cache directory
 * only when all of this holds: its name is a cache directory's; it is a real
 * directory owned by the current user, holding nothing but regular files that
 * user owns; nothing in it was modified for
 * {@value #UNUSED_DAYS_PROPERTY} days (default {@value #DEFAULT_UNUSED_DAYS});
 * this JVM has not claimed it; and an exclusive lock on its
 * {@value #IN_USE_FILE} can be taken, so no other JVM has. The library files
 * go first: a library some process still has loaded cannot be deleted on
 * Windows, and then nothing of the directory is removed. Only a base directory
 * that passed the loader's privacy checks is swept, so no other user can have
 * put a link in it.
 *
 * <p><strong>Concurrent JVMs.</strong> Claiming and sweeping exclude each
 * other through {@value #GATE_FILE} in the base directory (never deleted):
 * a claim holds it shared, a sweep exclusively and only if it is free right
 * now. A JVM that finds its library gone after waiting for a sweep extracts
 * it again before loading. All of it is best effort: a file system without
 * locks leaves the age rule, and no failure here ever fails the library load.
 */
final class NativeCacheSweep {

    /** Per cache directory: locked (shared) while a JVM has the library loaded; mtime = last load. */
    static final String IN_USE_FILE = ".vespera-in-use";
    /** In the base directory: serializes claims (shared) against sweeps (exclusive). */
    static final String GATE_FILE = ".vespera-native-sweep.lock";
    /** Days a cache directory must be unused before it is removed; {@code 0} or less disables the sweep. */
    static final String UNUSED_DAYS_PROPERTY = "vespera.native.unusedDays";
    static final long DEFAULT_UNUSED_DAYS = 30;
    /** How long a claim waits for a running sweep before going on without the gate. */
    static final long GATE_WAIT_MILLIS = 2_000;

    /** Name of a cache directory up to the {@link VesperaNativeLoader#DIGEST_PREFIX_HEX} digits of the digest. */
    static final String DIR_PREFIX = "vespera-native-";

    /** System property prefix (+ the directory) under which every class loader's copy records a held directory. */
    static final String JVM_HELD_PREFIX = "vespera.native.inUse.";

    /** Cache directories this class claimed, with the channel whose lock says so (open until exit). */
    private static final Map<Path, FileChannel> HELD = new HashMap<>();

    private NativeCacheSweep() {
    }

    /**
     * Serialises every use of the gate and marker files within this JVM,
     * across class loaders (an interned string is the one object all copies of
     * this class share). File locks belong to the whole JVM: a second channel
     * on a locked file gets {@code OverlappingFileLockException} instead of
     * waiting, and on POSIX closing it drops the lock the first one holds. So
     * without this, a web application claiming its library while another one's
     * sweep thread works in the same JVM would skip the gate and, on closing
     * its own channel, take the gate (or a marker lock) away from that sweep.
     */
    private static final Object JVM_GATE = "com.devfive.vespera.bridge.NativeCacheSweep.gate".intern();

    /** Extracts the library again (a sweep removed it while this JVM waited). */
    @FunctionalInterface
    interface Extractor {
        VesperaNativeLoader.Extracted extract() throws IOException;
    }

    /**
     * Mark the directory of {@code extracted} as used by this JVM before the
     * library is loaded from it. A copy in a fresh per-JVM directory is
     * returned as is. Otherwise, under the shared gate: the library is
     * extracted again when a sweep removed it meanwhile, then its directory is
     * {@linkplain #hold held}.
     *
     * @throws IOException only from {@code again}
     */
    static VesperaNativeLoader.Extracted claim(
            VesperaNativeLoader.Extracted extracted, Extractor again, long nowMillis) throws IOException {
        if (!extracted.reusable()) {
            return extracted;
        }
        Path base = extracted.library().getParent().getParent();
        synchronized (JVM_GATE) {
            FileChannel gate = openQuietly(base.resolve(GATE_FILE));
            try {
                lockShared(gate, GATE_WAIT_MILLIS);
                VesperaNativeLoader.Extracted current = extracted;
                if (!Files.isRegularFile(current.library(), LinkOption.NOFOLLOW_LINKS)) {
                    current = again.extract();
                }
                if (current.reusable()) {
                    hold(current.library().getParent(), nowMillis);
                }
                return current;
            } finally {
                closeQuietly(gate); // releases the gate lock
            }
        }
    }

    /**
     * Extract with {@code extractor}, then {@link #claim} the result. The
     * extraction runs before the gate is taken, so another JVM's sweep may
     * remove an old cache directory without a valid library (or the temporary
     * file just created in it) underneath it: that shows as a
     * {@link NoSuchFileException} and is answered by extracting once more.
     */
    static VesperaNativeLoader.Extracted extractAndClaim(Extractor extractor, long nowMillis) throws IOException {
        VesperaNativeLoader.Extracted first;
        try {
            first = extractor.extract();
        } catch (NoSuchFileException sweptUnderneath) {
            first = extractor.extract();
        }
        return claim(first, extractor, nowMillis);
    }

    /**
     * Touch {@value #IN_USE_FILE} of {@code dir} and hold a shared lock on it
     * for the life of this JVM. Returns whether the directory is held (the
     * touch alone already keeps it for {@value #UNUSED_DAYS_PROPERTY} days).
     * Never throws.
     *
     * <p>File locks belong to the whole JVM, and on POSIX closing any channel
     * on a file drops every lock the process holds on it. So a directory
     * another class loader's copy of this class already holds (recorded in a
     * system property, the one registry all of them share) is only touched:
     * no second channel is ever opened on its marker.
     */
    static boolean hold(Path dir, long nowMillis) {
        Path marker = dir.resolve(IN_USE_FILE);
        synchronized (HELD) {
            if (heldByThisJvm(dir)) {
                touch(marker, nowMillis);
                return true;
            }
            FileChannel channel = openQuietly(marker);
            if (channel == null) {
                return false;
            }
            touch(marker, nowMillis);
            if (lockShared(channel, 0)) {
                HELD.put(dir, channel);
                jvmWide(dir, true);
                return true;
            }
            closeQuietly(channel);
            return false;
        }
    }

    /** Whether this JVM holds {@code dir}, through this class or another class loader's copy of it. */
    static boolean heldByThisJvm(Path dir) {
        synchronized (HELD) {
            if (HELD.containsKey(dir)) {
                return true;
            }
        }
        try {
            return System.getProperty(JVM_HELD_PREFIX.concat(dir.toString())) != null;
        } catch (RuntimeException denied) {
            return false;
        }
    }

    /** Give {@code dir} up again: its library could not be loaded after all (and tests). */
    static void release(Path dir) {
        synchronized (HELD) {
            FileChannel channel = HELD.remove(dir);
            if (channel != null) {
                jvmWide(dir, false);
                closeQuietly(channel);
            }
        }
    }

    private static void jvmWide(Path dir, boolean held) {
        String property = JVM_HELD_PREFIX.concat(dir.toString());
        try {
            if (held) {
                System.setProperty(property, "true");
            } else {
                System.clearProperty(property);
            }
        } catch (RuntimeException denied) {
            // This class loader's HELD still knows.
        }
    }

    private static void touch(Path marker, long nowMillis) {
        try {
            Files.setLastModifiedTime(marker, FileTime.fromMillis(nowMillis));
        } catch (IOException | RuntimeException bestEffort) {
            // The lock still marks the directory as in use.
        }
    }

    private static FileChannel openQuietly(Path file) {
        try {
            return FileChannel.open(file, StandardOpenOption.CREATE, StandardOpenOption.READ,
                    StandardOpenOption.WRITE, LinkOption.NOFOLLOW_LINKS);
        } catch (IOException | RuntimeException unavailable) {
            return null;
        }
    }

    private static void closeQuietly(FileChannel channel) {
        if (channel != null) {
            try {
                channel.close();
            } catch (IOException ignored) {
                // nothing to report
            }
        }
    }

    /** A shared lock on all of {@code channel}, retried for {@code waitMillis}; {@code false} when not obtained. */
    private static boolean lockShared(FileChannel channel, long waitMillis) {
        if (channel == null) {
            return false;
        }
        long deadline = System.nanoTime() + waitMillis * 1_000_000L;
        while (true) {
            try {
                if (channel.tryLock(0, Long.MAX_VALUE, true) != null) {
                    return true;
                }
            } catch (IOException | RuntimeException unsupportedOrOverlapping) {
                // No locks here, or this JVM (another class loader) already holds one.
                return false;
            }
            if (System.nanoTime() - deadline >= 0) {
                return false;
            }
            try {
                Thread.sleep(20);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                return false;
            }
        }
    }

    /** {@value #UNUSED_DAYS_PROPERTY} in milliseconds ({@code 0}: disabled; malformed: the default). */
    static long unusedMillis() {
        long days = DEFAULT_UNUSED_DAYS;
        try {
            String raw = System.getProperty(UNUSED_DAYS_PROPERTY);
            if (raw != null && !raw.isBlank()) {
                days = Long.parseLong(raw.trim());
            }
        } catch (RuntimeException malformedOrDenied) {
            days = DEFAULT_UNUSED_DAYS;
        }
        return days <= 0 ? 0 : Math.multiplyExact(Math.min(days, 36_500), 24L * 60 * 60 * 1000);
    }

    /**
     * {@link #sweepUnused(Path, long, UserPrincipal, long)} of the base
     * directory {@code extracted} was loaded from, as the current user with
     * the configured age. A copy in a fresh per-JVM directory has no verified
     * base, so nothing is swept. Honours
     * {@code -Dvespera.native.cleanupLegacy=false}. Never throws.
     */
    static int sweepUnused(VesperaNativeLoader.Extracted extracted, long nowMillis) {
        try {
            long unused = unusedMillis();
            if (!extracted.reusable() || unused <= 0
                    || "false".equalsIgnoreCase(System.getProperty("vespera.native.cleanupLegacy"))) {
                return 0;
            }
            return sweepUnused(extracted.library().getParent().getParent(), nowMillis,
                    VesperaNativeLoader.currentUser(), unused);
        } catch (IOException | RuntimeException bestEffort) {
            return 0;
        }
    }

    /**
     * Remove every cache directory of {@code base} that {@code me} owns, no
     * JVM has claimed and nothing touched for {@code unusedMillis}. Returns
     * the number removed; {@code 0} when another JVM is claiming or sweeping
     * right now. Never throws.
     */
    static int sweepUnused(Path base, long nowMillis, UserPrincipal me, long unusedMillis) {
        if (unusedMillis <= 0) {
            return 0;
        }
        synchronized (JVM_GATE) {
            return sweepUnusedGated(base, nowMillis, me, unusedMillis);
        }
    }

    private static int sweepUnusedGated(Path base, long nowMillis, UserPrincipal me, long unusedMillis) {
        FileChannel gate = openQuietly(base.resolve(GATE_FILE));
        if (gate == null) {
            return 0;
        }
        int removed = 0;
        try {
            FileLock exclusive = gate.tryLock();
            if (exclusive == null) {
                return 0;
            }
            List<Path> candidates = entriesOf(base);
            for (Path dir : candidates) {
                if (!isCacheDirName(dir.getFileName().toString())) {
                    continue;
                }
                try {
                    if (removeIfUnused(dir, nowMillis, me, unusedMillis)) {
                        removed++;
                    }
                } catch (IOException | RuntimeException inUseOrNotOurs) {
                    // Loaded (Windows), not ours, or changed under us: leave it.
                }
            }
        } catch (IOException | RuntimeException unavailable) {
            // No lock, an overlapping one in this JVM, or an unreadable base: nothing more to sweep.
        } finally {
            closeQuietly(gate);
        }
        return removed;
    }

    static boolean isCacheDirName(String name) {
        boolean hex = name.startsWith(DIR_PREFIX)
                && name.length() == DIR_PREFIX.length() + VesperaNativeLoader.DIGEST_PREFIX_HEX;
        for (int i = DIR_PREFIX.length(); hex && i < name.length(); i++) {
            char c = name.charAt(i);
            hex = c >= '0' && c <= '9' || c >= 'a' && c <= 'f';
        }
        return hex;
    }

    /** One cache directory, under the exclusive gate. */
    static boolean removeIfUnused(Path dir, long nowMillis, UserPrincipal me, long unusedMillis)
            throws IOException {
        if (heldByThisJvm(dir) || !unused(dir, nowMillis, me, unusedMillis)) {
            return false;
        }
        Path marker = dir.resolve(IN_USE_FILE);
        boolean marked = Files.exists(marker, LinkOption.NOFOLLOW_LINKS);
        List<Path> files;
        try (FileChannel channel = FileChannel.open(marker, StandardOpenOption.CREATE, StandardOpenOption.READ,
                StandardOpenOption.WRITE, LinkOption.NOFOLLOW_LINKS)) {
            if (channel.tryLock() == null) {
                return false; // a JVM has the library loaded
            }
            // Under the lock: a JVM that claimed it since the first look touched the marker.
            if (marked && nowMillis - Files.getLastModifiedTime(marker, LinkOption.NOFOLLOW_LINKS).toMillis()
                    < unusedMillis) {
                return false;
            }
            files = entriesOf(dir);
            files.remove(marker);
            // Libraries before leftovers: when one is still loaded (Windows) nothing is removed.
            files.sort((a, b) -> Boolean.compare(isLeftover(a), isLeftover(b)));
            for (Path file : files) {
                Files.delete(file);
            }
        }
        // Closed first: Windows keeps an open file's name until its last handle goes.
        Files.delete(marker);
        Files.delete(dir);
        return true;
    }

    private static boolean isLeftover(Path file) {
        return file.getFileName().toString().endsWith(".tmp");
    }

    /**
     * Whether {@code dir} is a real directory {@code me} owns that holds only
     * regular files {@code me} owns ({@link CurrentUser#owns}), none of them (nor
     * the directory) modified within {@code unusedMillis}. The age is looked at
     * first: it spares a directory still in use the lookup of every owner.
     */
    private static boolean unused(Path dir, long nowMillis, UserPrincipal me, long unusedMillis)
            throws IOException {
        BasicFileAttributes attrs = Files.readAttributes(dir, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        if (attrs.isSymbolicLink() || attrs.isOther() || !attrs.isDirectory()
                || nowMillis - attrs.lastModifiedTime().toMillis() < unusedMillis) {
            return false;
        }
        List<Path> files = entriesOf(dir);
        for (Path file : files) {
            BasicFileAttributes fileAttrs =
                    Files.readAttributes(file, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
            if (!fileAttrs.isRegularFile()
                    || nowMillis - fileAttrs.lastModifiedTime().toMillis() < unusedMillis) {
                return false;
            }
        }
        if (!CurrentUser.owns(me, Files.getOwner(dir, LinkOption.NOFOLLOW_LINKS))) {
            return false;
        }
        for (Path file : files) {
            if (!CurrentUser.owns(me, Files.getOwner(file, LinkOption.NOFOLLOW_LINKS))) {
                return false;
            }
        }
        return true;
    }

    private static List<Path> entriesOf(Path dir) throws IOException {
        List<Path> entries = new ArrayList<>();
        try (DirectoryStream<Path> listing = Files.newDirectoryStream(dir)) {
            for (Path entry : listing) {
                entries.add(entry);
            }
        } catch (DirectoryIteratorException failed) {
            throw failed.getCause();
        }
        return entries;
    }
}
