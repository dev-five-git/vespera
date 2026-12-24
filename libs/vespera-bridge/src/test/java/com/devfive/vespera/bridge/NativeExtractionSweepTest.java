package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.DirectoryIteratorException;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.UserPrincipal;
import java.util.Comparator;
import java.util.Iterator;
import java.util.NoSuchElementException;
import java.util.Random;
import java.util.regex.Pattern;
import org.junit.jupiter.api.Test;

/** {@link NativeExtractionSweep}: which fresh directories are removed, and never anything else. */
class NativeExtractionSweepTest {

    private static final long NOW = System.currentTimeMillis();
    private static final FileTime OLD =
            FileTime.fromMillis(NOW - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 60_000);

    private static boolean posix() {
        return Path.of(System.getProperty("java.io.tmpdir")).getFileSystem()
                .supportedFileAttributeViews().contains("posix");
    }

    /** A principal that owns nothing: every candidate is "not ours". */
    private static final UserPrincipal SOMEONE_ELSE = new UserPrincipal() {
        @Override
        public String getName() {
            return "someone-else";
        }
    };

    @Test
    void onlyFreshOrNonCacheNamesAreCandidates() {
        assertTrue(NativeExtractionSweep.isFreshDirName("vespera-native-fresh-1234567890123456"));
        assertTrue(NativeExtractionSweep.isFreshDirName("vespera-native-fresh-7"));
        assertTrue(NativeExtractionSweep.isFreshDirName("vespera-native-4711"));
        assertTrue(NativeExtractionSweep.isFreshDirName("vespera-native-12345678901234567"));
        // A cache directory is 16 hex digits: a legacy 16-digit name could be one, so it is kept.
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-1234567890123456"));
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-abcdef0123456789"));
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-fresh-"));
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-notes"));
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-"));
        assertFalse(NativeExtractionSweep.isFreshDirName("vespera-native-4711.dll"));
    }

    /** The sweeps tell names apart without regular expressions: these are the names they mean. */
    @Test
    void theNamesASweepConsidersAreTheOnesTheLoaderGives() {
        Pattern cache = Pattern.compile("vespera-native-[0-9a-f]{16}");
        Pattern fresh = Pattern.compile("vespera-native-fresh-\\d+|vespera-native-(?!\\d{16}$)\\d+");
        Pattern legacy = Pattern.compile("vespera-\\d+\\.(dll|so|dylib)");
        String[] parts = {"vespera-", "vespera-native-", "native-", "fresh-", "1", "22", "0123456789abcdef",
                "1234567890123456", "12345678", "a", "g", "F", ".", ".dll", ".so", ".dylib", ".tmp", "\u0661", "-", " "};
        Random random = new Random(20261224);
        int[] found = new int[3];
        for (int i = 0; i < 50_000; i++) {
            StringBuilder text = new StringBuilder(parts[random.nextInt(2)]);
            for (int n = random.nextInt(4); n > 0; n--) {
                text.append(parts[random.nextInt(parts.length)]);
            }
            String name = text.toString();
            assertEquals(cache.matcher(name).matches(), NativeCacheSweep.isCacheDirName(name), name);
            assertEquals(fresh.matcher(name).matches(), NativeExtractionSweep.isFreshDirName(name), name);
            assertEquals(legacy.matcher(name).matches(), NativeExtractionSweep.isLegacyExtraction(name), name);
            found[0] += cache.matcher(name).matches() ? 1 : 0;
            found[1] += fresh.matcher(name).matches() ? 1 : 0;
            found[2] += legacy.matcher(name).matches() ? 1 : 0;
        }
        assertTrue(Math.min(found[0], Math.min(found[1], found[2])) > 100, "the names meet every pattern");
    }

    @Test
    void aFreshDirectoryOfAnotherOwnerIsNeverRemoved() throws IOException {
        Path tmp = Files.createTempDirectory("vespera-native-sweep-owner-");
        try {
            Path fresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "1"));
            Path copy = Files.writeString(fresh.resolve("demo.so"), "x");
            Files.setLastModifiedTime(fresh, OLD);

            assertEquals(0, NativeExtractionSweep.sweep(tmp, NOW, SOMEONE_ELSE));
            assertTrue(Files.isRegularFile(copy));
            assertEquals(0, NativeExtractionSweep.sweep(tmp.resolve("missing"), NOW, SOMEONE_ELSE));
        } finally {
            deleteTree(tmp);
        }
    }

    /**
     * A listing that fails while it is read ends the sweep with nothing removed; it does not
     * escape as an unchecked exception (the library is already loaded when the sweep runs).
     */
    @Test
    void aListingThatFailsWhileReadIsAbandonedWithoutThrowing() throws IOException {
        Path tmp = Files.createTempDirectory("vespera-native-sweep-readdir-");
        try {
            Path fresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "5"));
            Files.setLastModifiedTime(fresh, OLD);

            assertEquals(0, NativeExtractionSweep.sweep(tmp, NOW, me(tmp), dir -> failingListing()));
            assertTrue(Files.isDirectory(fresh), "nothing is removed from a listing that failed");
        } finally {
            deleteTree(tmp);
        }
    }

    /**
     * The start-up cleanup lists the temp directory once, filtered to {@code vespera-*}, and runs
     * both passes over that listing: an old legacy file and an old fresh directory go, a young
     * fresh directory, a cache directory and unrelated entries stay.
     */
    @Test
    void oneFilteredListingServesTheLegacyCleanupAndTheSweep() throws IOException {
        Path tmp = Files.createTempDirectory("vespera-native-sweep-combined-");
        try {
            String suffix = posix() ? ".so" : ".dll";
            Path legacy = Files.writeString(tmp.resolve("vespera-123" + suffix), "x");
            Files.setLastModifiedTime(legacy, OLD);
            Path oldFresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "8"));
            Files.writeString(oldFresh.resolve("demo" + suffix), "x");
            Files.setLastModifiedTime(oldFresh, OLD);
            Path youngFresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "9"));
            Path cache = Files.createDirectory(tmp.resolve("vespera-native-0123456789abcdef"));
            Files.setLastModifiedTime(cache, OLD);
            Path unrelated = Files.writeString(tmp.resolve("other-123" + suffix), "x");
            Files.setLastModifiedTime(unrelated, OLD);
            int[] listings = {0};
            UserPrincipal me = me(tmp);

            int[] removed = NativeExtractionSweep.cleanupTempDir(tmp, NOW, me, dir -> {
                listings[0]++;
                return Files.newDirectoryStream(dir, entry -> entry.getFileName().toString()
                        .startsWith(NativeExtractionSweep.TMP_ENTRY_PREFIX));
            });

            assertArrayEquals(new int[] {1, 1}, removed);
            assertEquals(1, listings[0]);
            assertFalse(Files.exists(legacy));
            assertFalse(Files.exists(oldFresh));
            assertTrue(Files.isDirectory(youngFresh));
            assertTrue(Files.isDirectory(cache));
            assertTrue(Files.isRegularFile(unrelated));
            assertArrayEquals(new int[] {0, 0},
                    NativeExtractionSweep.cleanupTempDir(tmp, NOW, me, dir -> failingListing()));
        } finally {
            deleteTree(tmp);
        }
    }

    @Test
    void aYoungFreshDirectoryIsLeftToItsJvm() throws IOException {
        Path tmp = Files.createTempDirectory("vespera-native-sweep-young-");
        try {
            Path fresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "2"));
            assertEquals(0, NativeExtractionSweep.sweep(tmp, NOW, me(tmp)));
            assertTrue(Files.isDirectory(fresh));
        } finally {
            deleteTree(tmp);
        }
    }

    @Test
    void byPathRemovalDeletesOwnedFilesOfAnOldDirectoryThenTheDirectory() throws IOException {
        Path fresh = Files.createTempDirectory("vespera-native-sweep-path-");
        try {
            Path copy = Files.writeString(fresh.resolve("demo.dll"), "x");
            Files.setLastModifiedTime(fresh, OLD);
            assertFalse(NativeExtractionSweep.removeByPath(fresh, SOMEONE_ELSE, NOW));
            assertTrue(Files.isRegularFile(copy));

            assertTrue(NativeExtractionSweep.removeByPath(fresh, me(fresh), NOW));
            assertFalse(Files.exists(fresh));
        } finally {
            deleteTree(fresh);
        }
    }

    @Test
    void byPathRemovalKeepsADirectoryThatStillHoldsSomething() throws IOException {
        Path fresh = Files.createTempDirectory("vespera-native-sweep-held-");
        try {
            Path held = Files.createDirectory(fresh.resolve("held"));
            Files.writeString(held.resolve("still-open"), "x");
            Files.setLastModifiedTime(fresh, OLD);
            assertThrows(IOException.class, () -> NativeExtractionSweep.removeByPath(fresh, me(fresh), NOW));
            assertTrue(Files.isDirectory(held));
        } finally {
            deleteTree(fresh);
        }
    }

    /** A symbolic link named like a fresh directory is never followed, and its target is untouched. */
    @Test
    void aSymlinkedFreshDirectoryIsNeverFollowed() throws IOException {
        assumeTrue(posix(), "symbolic links and SecureDirectoryStream: POSIX only");
        Path tmp = Files.createTempDirectory("vespera-native-sweep-link-");
        Path victim = Files.createTempDirectory("vespera-native-sweep-victim-");
        try {
            Path victimFile = Files.writeString(victim.resolve("victim.dll"), "keep me");
            Files.setLastModifiedTime(victimFile, OLD);
            Files.setLastModifiedTime(victim, OLD);
            Path link = Files.createSymbolicLink(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "3"), victim);

            assertEquals(0, NativeExtractionSweep.sweep(tmp, NOW));
            assertTrue(Files.isSymbolicLink(link), "the link is not ours to remove either");
            assertEquals("keep me", Files.readString(victimFile));
        } finally {
            deleteTree(tmp);
            deleteTree(victim);
        }
    }

    /** A link inside an old fresh directory is never unlinked (only regular files are) and never followed. */
    @Test
    void aLinkInsideAFreshDirectoryIsNeverFollowedOrRemoved() throws IOException {
        assumeTrue(posix(), "symbolic links and SecureDirectoryStream: POSIX only");
        Path tmp = Files.createTempDirectory("vespera-native-sweep-inner-");
        Path victim = Files.createTempDirectory("vespera-native-sweep-inner-victim-");
        try {
            Path victimFile = Files.writeString(victim.resolve("victim.dll"), "keep me");
            Path fresh = Files.createDirectory(tmp.resolve(NativeExtractionSweep.FRESH_PREFIX + "4"));
            Path link = Files.createSymbolicLink(fresh.resolve("demo.dll"), victimFile);
            Files.setLastModifiedTime(fresh, OLD);

            assertEquals(0, NativeExtractionSweep.sweep(tmp, NOW));
            assertTrue(Files.isSymbolicLink(link));
            assertEquals("keep me", Files.readString(victimFile));
        } finally {
            deleteTree(tmp);
            deleteTree(victim);
        }
    }

    /** The owner the sweep runs as, for directories a test creates itself. */
    private static UserPrincipal me(Path dir) throws IOException {
        return Files.getOwner(dir);
    }

    /**
     * A listing whose iteration fails the way a read error on the directory does
     * ({@link DirectoryIteratorException} from {@code hasNext}).
     */
    static DirectoryStream<Path> failingListing() {
        return new DirectoryStream<>() {
            @Override
            public Iterator<Path> iterator() {
                return new Iterator<>() {
                    @Override
                    public boolean hasNext() {
                        throw new DirectoryIteratorException(new IOException("readdir failed"));
                    }

                    @Override
                    public Path next() {
                        throw new NoSuchElementException();
                    }
                };
            }

            @Override
            public void close() {
                // Nothing was opened.
            }
        };
    }

    private static void deleteTree(Path root) throws IOException {
        if (!Files.exists(root, LinkOption.NOFOLLOW_LINKS)) {
            return;
        }
        try (var paths = Files.walk(root)) {
            for (Path path : paths.sorted(Comparator.reverseOrder()).toList()) {
                Files.deleteIfExists(path);
            }
        }
    }

    @Test
    void aMissingFileKeyNeverVerifiesTheDirectory() {
        // A file system without file keys reports null: the directory is not the one checked.
        assertFalse(NativeExtractionSweep.sameKey(null, null));
        assertFalse(NativeExtractionSweep.sameKey(null, "key"));
        assertFalse(NativeExtractionSweep.sameKey("key", null));
        assertFalse(NativeExtractionSweep.sameKey("key", "other"));
        assertTrue(NativeExtractionSweep.sameKey("key", "key"));
    }

    @Test
    void orphanCopySweepTakesOnlyOldOwnedTempFilesOfThatLibrary() throws IOException {
        Path dir = Files.createTempDirectory("vespera-native-copies-");
        try {
            UserPrincipal owner = me(dir);
            Path old = Files.writeString(dir.resolve("demo.dll.1.tmp"), "partial");
            Files.setLastModifiedTime(old, OLD);
            Path fresh = Files.writeString(dir.resolve("demo.dll.2.tmp"), "in progress");
            Path foreign = Files.writeString(dir.resolve("other.dll.3.tmp"), "x");
            Files.setLastModifiedTime(foreign, OLD);

            assertEquals(0, NativeExtractionSweep.sweepOrphanCopies(dir, "demo.dll", NOW, SOMEONE_ELSE));
            assertTrue(Files.exists(old), "a copy this user does not own is kept");

            assertEquals(1, NativeExtractionSweep.sweepOrphanCopies(dir, "demo.dll", NOW, owner));
            assertTrue(Files.notExists(old), "an old copy of this library is removed");
            assertTrue(Files.isRegularFile(fresh), "a young copy may belong to a JVM still writing it");
            assertTrue(Files.isRegularFile(foreign), "another library's temp file is never touched");
        } finally {
            deleteTree(dir);
        }
    }

    @Test
    void extractionRemovesAnOrphanedCopyLeftByAKilledJvm() throws IOException {
        Path base = Files.createTempDirectory("vespera-native-orphan-");
        try {
            byte[] content = "pretend cdylib".getBytes(StandardCharsets.UTF_8);
            VesperaNativeLoader.ResourceOpener opener = () -> new ByteArrayInputStream(content);
            Path lib = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base, opener);
            Path dir = lib.getParent();
            Files.delete(lib);
            Path orphan = Files.writeString(dir.resolve("demo.dll.1234.tmp"), "partial");
            Files.setLastModifiedTime(orphan, OLD);
            Path fresh = Files.writeString(dir.resolve("demo.dll.5678.tmp"), "in progress");

            Path again = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base, opener);
            assertEquals(lib, again);
            assertArrayEquals(content, Files.readAllBytes(again));
            assertTrue(Files.notExists(orphan), "extracting again removes the old orphaned copy");
            assertTrue(Files.isRegularFile(fresh), "a young copy is kept for the JVM writing it");
        } finally {
            deleteTree(base);
        }
    }
}
