package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.file.DirectoryIteratorException;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.SecureDirectoryStream;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.PosixFileAttributeView;
import java.nio.file.attribute.PosixFileAttributes;
import java.nio.file.attribute.UserPrincipal;
import java.util.ArrayList;
import java.util.List;

/**
 * Best-effort removal of the fresh per-JVM extraction directories a previous
 * run left in the system temp directory (see {@link VesperaNativeLoader}).
 *
 * <p>The temp directory is shared, so a directory another user controls can
 * carry a fresh-looking name, and an entry of ours can be replaced by a link
 * between a check and the next operation on it. Therefore:
 * <ul>
 *   <li>a name is a candidate only when it cannot be a content-addressed cache
 *       directory: {@link #FRESH_PREFIX} followed by digits, or the legacy
 *       digits-only {@code Files.createTempDirectory("vespera-native-")} name
 *       whose length is not that of a cache directory's hash;</li>
 *   <li>a directory is removed only when it is a real directory (no link, no
 *       other file type), owned by the current user, and older than
 *       {@link VesperaNativeLoader#LEGACY_MIN_AGE_MILLIS};</li>
 *   <li>where the file system supports {@link SecureDirectoryStream} (POSIX)
 *       every step is relative to an open file descriptor, with
 *       {@code NOFOLLOW_LINKS}: a link is never followed, and the directory
 *       opened is verified to be the one checked (same file key, owner);
 *       only regular files owned by the current user are unlinked, then the
 *       directory itself (which fails unless it is empty);</li>
 *   <li>elsewhere (Windows) the same checks apply by path, without a
 *       secure stream: the directory and each entry are read with
 *       {@code NOFOLLOW_LINKS} and must be owned by the current user; a
 *       directory still holding a loaded library is left (its file is locked
 *       until its JVM exits).</li>
 * </ul>
 * Nothing outside a directory matching these rules is ever deleted.
 */
final class NativeExtractionSweep {

    /** Name prefix of a fresh per-JVM directory ({@code Files.createTempDirectory}). */
    static final String FRESH_PREFIX = "vespera-native-fresh-";

    private NativeExtractionSweep() {
    }

    /** Opens the listing of a directory: the file system's own, or a test double. */
    @FunctionalInterface
    interface DirectoryLister {
        DirectoryStream<Path> list(Path dir) throws IOException;
    }

    /**
     * Whether {@code name} may be a fresh per-JVM directory
     * ({@code vespera-native-fresh-<digits>}, legacy {@code vespera-native-<digits>}) and never a
     * content-addressed cache directory ({@code vespera-native-} followed by
     * {@link VesperaNativeLoader#DIGEST_PREFIX_HEX} hex digits): a legacy
     * digits-only name of exactly that length could be one, so it is kept.
     */
    static boolean isFreshDirName(String name) {
        int legacy = NativeCacheSweep.DIR_PREFIX.length();
        return name.startsWith(FRESH_PREFIX) && isNumber(name, FRESH_PREFIX.length(), name.length())
                || name.startsWith(NativeCacheSweep.DIR_PREFIX) && isNumber(name, legacy, name.length())
                        && name.length() - legacy != VesperaNativeLoader.DIGEST_PREFIX_HEX;
    }

    /** Whether {@code name} holds digits, and nothing else, from {@code start} to {@code end}. */
    private static boolean isNumber(String name, int start, int end) {
        for (int i = start; i < end; i++) {
            if (name.charAt(i) < '0' || name.charAt(i) > '9') {
                return false;
            }
        }
        return start < end;
    }

    /**
     * Sweep {@code tmpDir} as the current user. {@code -Dvespera.native.cleanupLegacy=false}
     * disables it. Returns the number of directories removed.
     */
    static int sweep(Path tmpDir, long nowMillis) {
        if ("false".equalsIgnoreCase(System.getProperty("vespera.native.cleanupLegacy"))) {
            return 0;
        }
        try {
            return sweep(tmpDir, nowMillis, VesperaNativeLoader.currentUser());
        } catch (IOException | SecurityException noCurrentUser) {
            return 0;
        }
    }

    /** {@link #sweep(Path, long)} for the given owner: directories and files must belong to {@code me}. */
    static int sweep(Path tmpDir, long nowMillis, UserPrincipal me) {
        return sweep(tmpDir, nowMillis, me, Files::newDirectoryStream);
    }

    /**
     * {@link #sweep(Path, long, UserPrincipal)} over the listing {@code lister} opens. A listing
     * that fails while it is read ({@link DirectoryIteratorException}) is abandoned like an
     * unreadable one, and so is a single entry whose contents cannot be read: the sweep is
     * opportunistic and must never fail the library load.
     */
    static int sweep(Path tmpDir, long nowMillis, UserPrincipal me, DirectoryLister lister) {
        try (DirectoryStream<Path> listing = lister.list(tmpDir)) {
            return sweepNames(tmpDir, listing, namesIn(listing), me, nowMillis);
        } catch (IOException | SecurityException | DirectoryIteratorException unreadableDir) {
            // Cleanup is purely opportunistic.
            return 0;
        }
    }

    /** Name of the thread the start-up cleanup runs on. */
    static final String THREAD_NAME = "vespera-native-sweep";

    /**
     * Run {@code cleanup} on a daemon thread of the lowest priority, so
     * {@link VesperaBridge#init(String)} never waits for a listing of the
     * (shared, often large) system temp directory or for file deletions.
     * Whatever {@code cleanup} throws ends on that thread, and a thread that
     * cannot be started is skipped: the library is loaded either way. Returns
     * the started thread ({@code null} when none could be started).
     */
    static Thread startBackground(Runnable cleanup) {
        try {
            Thread thread = new Sweeper(cleanup);
            thread.setDaemon(true);
            thread.setPriority(Thread.MIN_PRIORITY);
            thread.start();
            return thread;
        } catch (RuntimeException | OutOfMemoryError cannotStart) {
            // No thread to spare ("unable to create native thread") or not permitted.
            return null;
        }
    }

    private static final class Sweeper extends Thread {
        private final Runnable cleanup;

        Sweeper(Runnable cleanup) {
            super(THREAD_NAME);
            this.cleanup = cleanup;
        }

        @Override
        public void run() {
            try {
                cleanup.run();
            } catch (RuntimeException | LinkageError bestEffort) {
                // Cleanup is purely opportunistic.
            }
        }
    }

    /**
     * Everything swept after a load: the system temp directory {@code tmpDir}
     * ({@link #cleanupTempDir}) and the cache directories next to
     * {@code extracted} nothing used for a long time
     * ({@link NativeCacheSweep#sweepUnused}). Never throws.
     */
    static void cleanupAfterLoad(String tmpDir, VesperaNativeLoader.Extracted extracted, long nowMillis) {
        try {
            cleanupTempDir(Path.of(tmpDir), nowMillis);
        } catch (RuntimeException invalidPathOrDenied) {
            // Best-effort cleanup; the library is already loaded.
        }
        NativeCacheSweep.sweepUnused(extracted, nowMillis);
    }

    /** Prefix of every temp-directory entry either cleanup considers (legacy files, fresh directories). */
    static final String TMP_ENTRY_PREFIX = "vespera-";

    /**
     * The two start-up cleanups of {@code tmpDir} — {@link VesperaNativeLoader#cleanupLegacyExtractions}
     * and {@link #sweep} — over ONE listing of the (shared, often large) system temp directory,
     * filtered to {@value #TMP_ENTRY_PREFIX}{@code *} names, instead of one full listing each.
     * Honours {@code -Dvespera.native.cleanupLegacy=false}. Never throws.
     */
    static void cleanupTempDir(Path tmpDir, long nowMillis) {
        if ("false".equalsIgnoreCase(System.getProperty("vespera.native.cleanupLegacy"))) {
            return;
        }
        UserPrincipal me;
        try {
            me = VesperaNativeLoader.currentUser();
        } catch (IOException | SecurityException noCurrentUser) {
            return;
        }
        cleanupTempDir(tmpDir, nowMillis, me, new TmpEntries());
    }

    /** The {@value #TMP_ENTRY_PREFIX}{@code *} entries of a directory. */
    private static final class TmpEntries implements DirectoryLister, DirectoryStream.Filter<Path> {
        @Override
        public DirectoryStream<Path> list(Path dir) throws IOException {
            return Files.newDirectoryStream(dir, this);
        }

        @Override
        public boolean accept(Path entry) {
            return entry.getFileName().toString().startsWith(TMP_ENTRY_PREFIX);
        }
    }

    /**
     * {@link #cleanupTempDir(Path, long)} for the owner {@code me} over the listing {@code lister}
     * opens; returns {@code {legacy files deleted, fresh directories removed}}.
     */
    static int[] cleanupTempDir(Path tmpDir, long nowMillis, UserPrincipal me, DirectoryLister lister) {
        try (DirectoryStream<Path> listing = lister.list(tmpDir)) {
            List<Path> names = namesIn(listing);
            int legacy = cleanupLegacyNames(tmpDir, names, me, nowMillis);
            return new int[] {legacy, sweepNames(tmpDir, listing, names, me, nowMillis)};
        } catch (IOException | SecurityException | DirectoryIteratorException unreadableDir) {
            // Cleanup is purely opportunistic.
            return new int[] {0, 0};
        }
    }

    /** The {@link #sweep} pass over {@code names} of the still-open {@code listing} of {@code tmpDir}. */
    private static int sweepNames(Path tmpDir, DirectoryStream<Path> listing, List<Path> names,
            UserPrincipal me, long nowMillis) {
        int removed = 0;
        for (Path name : names) {
            if (!isFreshDirName(name.toString())) {
                continue;
            }
            try {
                boolean done = listing instanceof SecureDirectoryStream<Path> root
                        ? removeSecure(root, name, me, nowMillis)
                        : removeByPath(tmpDir.resolve(name), me, nowMillis);
                if (done) {
                    removed++;
                }
            } catch (IOException | SecurityException | DirectoryIteratorException inUseOrNotOurs) {
                // Still loaded (Windows), not ours, a link, not empty, or unreadable: leave it.
            }
        }
        return removed;
    }

    /**
     * POSIX: {@code name} is a directory of {@code root} opened without
     * following links, and every operation on it is relative to that
     * descriptor.
     */
    static boolean removeSecure(SecureDirectoryStream<Path> root, Path name, UserPrincipal me, long nowMillis)
            throws IOException {
        PosixFileAttributes checked = root.getFileAttributeView(name, PosixFileAttributeView.class,
                LinkOption.NOFOLLOW_LINKS).readAttributes();
        if (!removable(checked, me, nowMillis)) {
            return false;
        }
        try (SecureDirectoryStream<Path> dir = root.newDirectoryStream(name, LinkOption.NOFOLLOW_LINKS)) {
            PosixFileAttributes opened = dir.getFileAttributeView(PosixFileAttributeView.class).readAttributes();
            if (!sameKey(checked.fileKey(), opened.fileKey()) || !removable(opened, me, nowMillis)) {
                return false;
            }
            for (Path entry : namesIn(dir)) {
                PosixFileAttributes attrs = dir.getFileAttributeView(entry, PosixFileAttributeView.class,
                        LinkOption.NOFOLLOW_LINKS).readAttributes();
                if (attrs.isRegularFile() && me.equals(attrs.owner())) {
                    try {
                        dir.deleteFile(entry);
                    } catch (IOException loaded) {
                        // Not deletable right now: the directory stays.
                    }
                }
            }
        }
        // Still the directory that was checked? Then remove it (fails unless empty).
        if (!sameKey(checked.fileKey(), root.getFileAttributeView(name, PosixFileAttributeView.class,
                LinkOption.NOFOLLOW_LINKS).readAttributes().fileKey())) {
            return false;
        }
        root.deleteDirectory(name);
        return true;
    }

    /** Non-POSIX: the same checks by path, with {@code NOFOLLOW_LINKS} on the directory and each entry. */
    static boolean removeByPath(Path dir, UserPrincipal me, long nowMillis) throws IOException {
        BasicFileAttributes attrs = Files.readAttributes(dir, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        if (attrs.isSymbolicLink() || attrs.isOther() || !attrs.isDirectory()
                || !CurrentUser.owns(me, Files.getOwner(dir, LinkOption.NOFOLLOW_LINKS))
                || nowMillis - attrs.lastModifiedTime().toMillis() < VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS) {
            return false;
        }
        try (DirectoryStream<Path> entries = Files.newDirectoryStream(dir)) {
            for (Path entry : namesIn(entries)) {
                Path file = dir.resolve(entry);
                BasicFileAttributes fileAttrs =
                        Files.readAttributes(file, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
                if (fileAttrs.isRegularFile()
                        && CurrentUser.owns(me, Files.getOwner(file, LinkOption.NOFOLLOW_LINKS))) {
                    try {
                        Files.deleteIfExists(file);
                    } catch (IOException | SecurityException loaded) {
                        // Locked by a live JVM (Windows): leave it.
                    }
                }
            }
        }
        Files.deleteIfExists(dir);
        return true;
    }

    /**
     * Whether the directory opened now is the one checked. A file system without file keys
     * ({@code null}) verifies nothing, so the directory is kept.
     */
    static boolean sameKey(Object checkedKey, Object openedKey) {
        return checkedKey != null && checkedKey.equals(openedKey);
    }

    /** A real directory owned by {@code me} and older than the sweep's minimum age. */
    private static boolean removable(PosixFileAttributes attrs, UserPrincipal me, long nowMillis) {
        return attrs.isDirectory() && !attrs.isSymbolicLink() && me.equals(attrs.owner())
                && nowMillis - attrs.lastModifiedTime().toMillis() >= VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS;
    }

    /**
     * Best-effort removal of the in-progress copies a JVM killed mid-extraction left in the
     * content-addressed directory {@code dir}: regular files named {@code filename + ".*.tmp"}
     * (the names {@link VesperaNativeLoader#extractCopy} writes to) that the
     * current user owns and that are older than {@link VesperaNativeLoader#LEGACY_MIN_AGE_MILLIS},
     * so a concurrent JVM's copy still being written is kept. Honours
     * {@code -Dvespera.native.cleanupLegacy=false}. Never throws: the library load must not fail.
     */
    static void sweepOrphanCopies(Path dir, String filename, long nowMillis) {
        if ("false".equalsIgnoreCase(System.getProperty("vespera.native.cleanupLegacy"))) {
            return;
        }
        try {
            sweepOrphanCopies(dir, filename, nowMillis, VesperaNativeLoader.currentUser());
        } catch (IOException | SecurityException noCurrentUser) {
            // Cleanup is opportunistic.
        }
    }

    /** {@link #sweepOrphanCopies(Path, String, long)} for the owner {@code me}. Returns the delete count. */
    static int sweepOrphanCopies(Path dir, String filename, long nowMillis, UserPrincipal me) {
        String prefix = filename.concat(".");
        try (DirectoryStream<Path> entries = Files.newDirectoryStream(dir)) {
            int removed = 0;
            for (Path copy : entries) {
                String name = copy.getFileName().toString();
                if (!name.startsWith(prefix) || !name.endsWith(".tmp")) {
                    continue;
                }
                try {
                    if (ownedOldRegularFile(copy, me, nowMillis)
                            && Files.deleteIfExists(copy)) {
                        removed++;
                    }
                } catch (IOException | SecurityException inUseOrNotOurs) {
                    // Still being written (another JVM) or not ours: leave it.
                }
            }
            return removed;
        } catch (IOException | SecurityException | DirectoryIteratorException unreadableDir) {
            return 0;
        }
    }

    /**
     * {@code vespera-<digits>.(dll|so|dylib)}: legacy (pre content-addressing) extractions were
     * {@code Files.createTempFile("vespera-", suffix)} in {@code java.io.tmpdir}.
     */
    static boolean isLegacyExtraction(String name) {
        return name.startsWith(TMP_ENTRY_PREFIX)
                && (name.endsWith(".dll") || name.endsWith(".so") || name.endsWith(".dylib"))
                && isNumber(name, TMP_ENTRY_PREFIX.length(), name.lastIndexOf('.'));
    }

    /**
     * Best-effort removal of pre content-addressing extractions
     * ({@code vespera-<digits>.(dll|so|dylib)} directly in {@code tmpDir})
     * older than {@link VesperaNativeLoader#LEGACY_MIN_AGE_MILLIS}. A file another process
     * still has loaded either cannot be deleted (Windows — the failure is
     * ignored) or stays mapped by that process after unlinking (POSIX); the
     * age guard keeps an old JVM that is extracting right now from losing its
     * file before {@code System.load}. Disable with
     * {@code -Dvespera.native.cleanupLegacy=false}. Returns the delete count.
     * (The loader runs it through {@link #cleanupTempDir}, sharing one listing with {@link #sweep}.)
     */
    static int cleanupLegacyExtractions(Path tmpDir, long nowMillis) {
        return cleanupLegacyExtractions(tmpDir, nowMillis, dir -> Files.newDirectoryStream(dir, "vespera-*"));
    }

    /**
     * {@link #cleanupLegacyExtractions(Path, long)} over the listing {@code lister} opens. A
     * listing that fails while it is read ({@link DirectoryIteratorException}) ends the
     * cleanup, like an unreadable directory: the library is already loaded.
     */
    static int cleanupLegacyExtractions(Path tmpDir, long nowMillis, DirectoryLister lister) {
        if ("false".equalsIgnoreCase(System.getProperty("vespera.native.cleanupLegacy"))) {
            return 0;
        }
        try {
            return cleanupLegacyExtractions(tmpDir, nowMillis, lister, VesperaNativeLoader.currentUser());
        } catch (IOException | SecurityException noCurrentUser) {
            return 0;
        }
    }

    /**
     * {@link #cleanupLegacyExtractions(Path, long, DirectoryLister)} for the
     * owner {@code me}: only regular files {@code me} owns are candidates; a link is never followed
     * and never deleted as a legacy file, and another user's file is left alone.
     */
    static int cleanupLegacyExtractions(Path tmpDir, long nowMillis, DirectoryLister lister, UserPrincipal me) {
        int deleted = 0;
        try (DirectoryStream<Path> files = lister.list(tmpDir)) {
            for (Path file : files) {
                if (deleteLegacy(file, me, nowMillis)) {
                    deleted++;
                }
            }
        } catch (IOException | SecurityException | DirectoryIteratorException unreadableDir) {
            // Cleanup is purely opportunistic.
        }
        return deleted;
    }

    /** The legacy pass over entry {@code names} of {@code tmpDir} already listed by {@link #cleanupTempDir}. */
    private static int cleanupLegacyNames(Path tmpDir, List<Path> names, UserPrincipal me, long nowMillis) {
        int deleted = 0;
        for (Path name : names) {
            if (deleteLegacy(tmpDir.resolve(name), me, nowMillis)) {
                deleted++;
            }
        }
        return deleted;
    }

    /** Delete {@code file} when it is a legacy extraction {@code me} owns, old enough; never throws. */
    private static boolean deleteLegacy(Path file, UserPrincipal me, long nowMillis) {
        try {
            return isLegacyExtraction(file.getFileName().toString())
                    && ownedOldRegularFile(file, me, nowMillis)
                    && Files.deleteIfExists(file);
        } catch (IOException | SecurityException inUseOrDenied) {
            // In use by another process / not ours: leave it.
            return false;
        }
    }

    /**
     * A regular file, not a link, owned by {@code me} and older than
     * {@link VesperaNativeLoader#LEGACY_MIN_AGE_MILLIS}.
     */
    static boolean ownedOldRegularFile(Path file, UserPrincipal me, long nowMillis) throws IOException {
        BasicFileAttributes attrs = Files.readAttributes(file, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        return attrs.isRegularFile()
                && nowMillis - attrs.lastModifiedTime().toMillis() >= VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS
                && CurrentUser.owns(me, Files.getOwner(file, LinkOption.NOFOLLOW_LINKS));
    }

    private static List<Path> namesIn(DirectoryStream<Path> stream) throws IOException {
        List<Path> names = new ArrayList<>();
        for (Path path : stream) {
            names.add(path.getFileName());
        }
        return names;
    }
}
