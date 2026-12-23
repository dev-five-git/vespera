package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeFalse;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;

class VesperaNativeLoaderTest {

    /**
     * A copy another class loader already holds is valid and shared: a
     * failed load for that reason must not delete it (the next extraction
     * would otherwise race a missing file); any other load failure removes
     * the dead copy and its directory.
     */
    @Test
    void aPrivateCopyIsDeletedAfterAFailedLoadUnlessAnotherClassLoaderHoldsIt() {
        Path library = Path.of("cache", "abc", "libx.so");
        List<Path> deleted = new ArrayList<>();
        VesperaNativeLoader.TempFileDeleter deleter = deleted::add;

        VesperaNativeLoader.Extracted privateCopy = new VesperaNativeLoader.Extracted(library, false);
        UnsatisfiedLinkError shared = assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.loadExtracted(privateCopy, path -> {
                    throw new UnsatisfiedLinkError(
                            "Native Library " + path + " already loaded in another classloader");
                }, deleter));
        assertTrue(shared.getMessage().contains("another classloader"));
        assertTrue(deleted.isEmpty(), "private copy held by another class loader kept: " + deleted);

        assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.loadExtracted(privateCopy, path -> {
                    throw new UnsatisfiedLinkError("wrong ELF class");
                }, deleter));
        assertEquals(List.of(library, library.getParent()), deleted);

        // A copy in the shared content-addressed directory is never deleted, not even
        // the library file: a concurrent JVM may be loading that very file right now.
        deleted.clear();
        VesperaNativeLoader.Extracted reusableCopy = new VesperaNativeLoader.Extracted(library, true);
        UnsatisfiedLinkError sharedFailure = assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.loadExtracted(reusableCopy, path -> {
                    throw new UnsatisfiedLinkError("libdep.so: cannot open shared object file");
                }, deleter));
        assertTrue(sharedFailure.getMessage().contains("cannot open shared object"),
                sharedFailure.getMessage());
        assertEquals(List.of(), deleted, "the shared copy and its directory must survive a failed load");

        List<String> loaded = new ArrayList<>();
        VesperaNativeLoader.loadExtracted(privateCopy, loaded::add, deleter);
        assertEquals(List.of(library.toAbsolutePath().toString()), loaded);
        assertFalse(VesperaNativeLoader.loadedByAnotherClassLoader(new UnsatisfiedLinkError()));
    }

    @Test
    void utilityConstructorIsPrivateButWellFormed() throws Exception {
        var constructor = VesperaNativeLoader.class.getDeclaredConstructor();
        assertTrue(java.lang.reflect.Modifier.isPrivate(constructor.getModifiers()),
                "the utility class must not expose a non-private constructor");
        constructor.setAccessible(true);
        assertInstanceOf(VesperaNativeLoader.class, constructor.newInstance());
    }

    @Test
    void absentBundledLibraryReportsResolvedResourcePath() {
        VesperaNativeLoader.BundledNativeAbsent error = assertThrows(
                VesperaNativeLoader.BundledNativeAbsent.class,
                () -> VesperaNativeLoader.loadBundled("absent_" + UUID.randomUUID()));

        assertTrue(error.getMessage().startsWith("Not found in JAR: native/"), error.getMessage());
        // Every platform folder the loader tried for this host must be named.
        for (String platform : NativePlatformDetector.hostCandidatePlatforms(NativePlatformDetector.HOST)) {
            assertTrue(error.getMessage().contains("native/" + platform + "/"), error.getMessage());
        }
    }

    @Test
    void absentBundledLibraryDiagnosticsRunInsideAChildLoadedLoader() throws Exception {
        // The child copy of VesperaNativeLoader reaches the parent's package-private
        // BundledNativeIndex through the absent branch; a missing child-first entry
        // turns that into an IllegalAccessError instead of the absence message.
        try (ChildFirstLoader loader = new ChildFirstLoader(new URL[] {mainClassesUrl()})) {
            Throwable failure = invokeChildLoadBundled(loader, "absent_" + UUID.randomUUID());
            // Thrown by the child copy of the nested class, so compare by name, not instanceof.
            assertEquals(VesperaNativeLoader.BundledNativeAbsent.class.getName(), failure.getClass().getName());
            assertTrue(failure.getMessage().startsWith("Not found in JAR: native/"), failure.getMessage());
        }
    }

    @Test
    void osArchAndLibraryMappingsCoverSupportedTriples() throws Exception {
        String oldOs = System.getProperty("os.name");
        String oldArch = System.getProperty("os.arch");
        try {
            assertDetection("Windows 11", "amd64", "windows", "x86_64", "demo.dll");
            assertDetection("Mac OS X", "arm64", "macos", "aarch64", "libdemo.dylib");
            assertDetection("Darwin", "aarch64", "macos", "aarch64", "libdemo.dylib");
            assertDetection("FreeBSD", "riscv64", "freebsd", "riscv64", "libdemo.so");
            assertDetection("Linux", "x86_64", "linux", "x86_64", "libdemo.so");
        } finally {
            restoreProperty("os.name", oldOs);
            restoreProperty("os.arch", oldArch);
        }
    }

    @Test
    void digestHelperReadsWholeFileAndResetsDigest() throws Exception {
        Path temp = Files.createTempDirectory("vespera-native-loader-digest-");
        try {
            byte[] content = new byte[70 * 1024];
            for (int i = 0; i < content.length; i++) {
                content[i] = (byte) i;
            }
            Path file = temp.resolve("native.bin");
            Files.write(file, content);
            MessageDigest digest = MessageDigest.getInstance("SHA-256");
            digest.update("stale".getBytes(StandardCharsets.UTF_8));

            Method method = VesperaNativeLoader.class.getDeclaredMethod(
                    "digestOfFile", Path.class, MessageDigest.class);
            method.setAccessible(true);
            byte[] actual = (byte[]) method.invoke(null, file, digest);

            assertArrayEquals(MessageDigest.getInstance("SHA-256").digest(content), actual);
        } finally {
            deleteTree(temp);
        }
    }

    @Test
    void presentBundledResourceIsExtractedVerifiedAndRejectedOnlyAtSystemLoad() throws Exception {
        Path temp = Files.createTempDirectory("vespera-native-loader-resource-");
        String oldVerify = System.getProperty("vespera.native.verifyExtractedDigest");
        String oldDir = System.getProperty(VesperaNativeLoader.NATIVE_DIR_PROPERTY);
        try {
            String os = invokeString(VesperaNativeLoader.class, "detectOs");
            String arch = invokeString(VesperaNativeLoader.class, "detectArch");
            String libraryName = "fabricated_" + UUID.randomUUID().toString().replace("-", "");
            String filename = invokeString(VesperaNativeLoader.class, "mapLibraryName", os, libraryName);
            Path resource = temp.resolve("native").resolve(os + "-" + arch).resolve(filename);
            Files.createDirectories(resource.getParent());
            Files.write(resource, "not a native library".getBytes(StandardCharsets.UTF_8));
            System.setProperty("vespera.native.verifyExtractedDigest", "true");
            Path extractDir = Files.createDirectories(temp.resolve("extract"));
            System.setProperty(VesperaNativeLoader.NATIVE_DIR_PROPERTY, extractDir.toString());

            try (ChildFirstLoader loader = new ChildFirstLoader(
                    new URL[] {temp.toUri().toURL(), mainClassesUrl()})) {
                Throwable failure = invokeChildLoadBundled(loader, libraryName);
                UnsatisfiedLinkError error = assertInstanceOf(UnsatisfiedLinkError.class, failure);
                assertTrue(error.getMessage() != null && !error.getMessage().isBlank());
                // The rejection must come from the JVM's System.load of the copy, not from
                // an earlier extraction or digest check (their messages name "extract"/"integrity").
                assertTrue(java.util.Arrays.stream(error.getStackTrace()).anyMatch(frame ->
                                "java.lang.System".equals(frame.getClassName())
                                        && "load".equals(frame.getMethodName())),
                        "not thrown by System.load: " + error.getMessage());
                assertFalse(error.getMessage().contains("integrity check failed"), error.getMessage());
                assertFalse(error.getMessage().contains("Native library extraction failed"), error.getMessage());
            }
            // A shared, content-addressed copy that fails System.load is kept, not deleted:
            // a concurrent JVM may be loading that very file, and the next start re-verifies
            // it (the digest still matches) and reports the same load error again.
            try (var left = Files.walk(extractDir)) {
                assertEquals(1, left.filter(Files::isRegularFile)
                        .filter(file -> !file.getFileName().toString().startsWith(".")).count(),
                        "besides the in-use marker and the sweep gate");
            }
        } finally {
            restoreProperty("vespera.native.verifyExtractedDigest", oldVerify);
            restoreProperty(VesperaNativeLoader.NATIVE_DIR_PROPERTY, oldDir);
            deleteTree(temp);
        }
    }

    @Test
    void extractionIoFailureIsWrappedWithItsCause() throws Exception {
        Path temp = Files.createTempDirectory("vespera-native-loader-io-");
        try (ChildFirstLoader loader = new ChildFirstLoader(new URL[] {mainClassesUrl()}) {
            @Override
            public InputStream getResourceAsStream(String name) {
                if (name.startsWith("native/")) {
                    return new InputStream() {
                        @Override
                        public int read() throws IOException {
                            throw new IOException("fabricated read failure");
                        }
                    };
                }
                return super.getResourceAsStream(name);
            }
        }) {
            Throwable failure = invokeChildLoadBundled(loader, "fabricated_io");
            UnsatisfiedLinkError error = assertInstanceOf(UnsatisfiedLinkError.class, failure);
            assertTrue(error.getMessage().contains("fabricated read failure"), error.getMessage());
            assertInstanceOf(IOException.class, error.getCause());
        } finally {
            deleteTree(temp);
        }
    }

    @Test
    void digestAvailabilitySizeDigestAndCleanupDecisionsAreExact() throws Exception {
        assertEquals("SHA-256", VesperaNativeLoader.messageDigest("SHA-256").getAlgorithm());
        UnsatisfiedLinkError unavailable = assertThrows(
                UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.messageDigest("fabricated-missing-digest"));
        assertTrue(unavailable.getMessage().startsWith(
                "fabricated-missing-digest unavailable for native library verification:"),
                unavailable.getMessage());

        VesperaNativeLoader.requireMatchingSize("native/demo", 4, 4);
        UnsatisfiedLinkError size = assertThrows(
                UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.requireMatchingSize("native/demo", 4, 5));
        assertEquals(
                "Native library extraction failed for native/demo: copied 4 bytes but extracted file has 5 bytes.",
                size.getMessage());

        byte[] digest = new byte[] {1, 2, 3};
        VesperaNativeLoader.requireMatchingDigest("native/demo", digest, digest.clone());
        UnsatisfiedLinkError mismatch = assertThrows(
                UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.requireMatchingDigest(
                        "native/demo", digest, new byte[] {1, 2, 4}));
        assertEquals(
                "Native library integrity check failed for native/demo: extracted file does not match the bundled resource (corrupted or modified extraction).",
                mismatch.getMessage());

        Path temp = Files.createTempDirectory("vespera-native-loader-cleanup-");
        try {
            Path file = Files.writeString(temp.resolve("native.bin"), "x");
            VesperaNativeLoader.deleteAfterFailedLoad(file, Files::deleteIfExists);
            assertTrue(Files.notExists(file));
            Files.writeString(file, "still present");
            VesperaNativeLoader.deleteAfterFailedLoad(
                    file, path -> { throw new IOException("locked"); });
            assertEquals("still present", Files.readString(file));
        } finally {
            deleteTree(temp);
        }
    }

    // ── Content-addressed extraction ───────────────────────────────────────

    @Test
    void baseDirPrefersPropertyThenEnvThenPerUserTmpdir() {
        Map<String, String> props = new HashMap<>();
        Map<String, String> env = new HashMap<>();
        props.put("java.io.tmpdir", "tmp-root");
        props.put("user.name", "al ice/..\\x");
        assertEquals(Path.of("tmp-root", "vespera-al_ice_.._x-12df18b3"),
                VesperaNativeLoader.resolveBaseDir(props::get, env::get));
        env.put(VesperaNativeLoader.NATIVE_DIR_ENV, "  ");
        assertEquals(Path.of("tmp-root", "vespera-al_ice_.._x-12df18b3"),
                VesperaNativeLoader.resolveBaseDir(props::get, env::get));
        env.put(VesperaNativeLoader.NATIVE_DIR_ENV, "env-root");
        assertEquals(Path.of("env-root"),
                VesperaNativeLoader.resolveBaseDir(props::get, env::get));
        props.put(VesperaNativeLoader.NATIVE_DIR_PROPERTY, " prop-root ");
        assertEquals(Path.of("prop-root"),
                VesperaNativeLoader.resolveBaseDir(props::get, env::get));
    }

    @Test
    void invalidNativeDirBecomesAnUnsatisfiedLinkErrorNamingTheSetting() {
        Map<String, String> props = new HashMap<>();
        props.put(VesperaNativeLoader.NATIVE_DIR_PROPERTY, "bad\u0000dir");
        UnsatisfiedLinkError invalid = assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.resolveExtractionBaseDir(props::get, key -> null));
        assertTrue(invalid.getMessage().contains(VesperaNativeLoader.NATIVE_DIR_PROPERTY), invalid.getMessage());
        assertTrue(invalid.getMessage().contains(VesperaNativeLoader.NATIVE_DIR_ENV), invalid.getMessage());
        assertTrue(invalid.getCause() instanceof java.nio.file.InvalidPathException);
        props.put(VesperaNativeLoader.NATIVE_DIR_PROPERTY, "fine");
        assertEquals(Path.of("fine"), VesperaNativeLoader.resolveExtractionBaseDir(props::get, key -> null));
    }

    @Test
    void groupWritableAncestorOfThePrivateBaseFallsBack() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path root = Files.createTempDirectory("vespera-native-ancestor-");
        Path extracted = null;
        try {
            // /shared/apps (group-writable, not sticky) / native (private).
            Path shared = root.resolve("apps");
            Files.createDirectory(shared);
            Files.setPosixFilePermissions(shared, PosixFilePermissions.fromString("rwxrwxr-x"));
            Path base = shared.resolve("native");
            assertThrows(NativeExtractionDir.UnsafeDirectoryException.class, () -> {
                Files.createDirectory(base, PosixFilePermissions.asFileAttribute(
                        PosixFilePermissions.fromString("rwx------")));
                NativeExtractionDir.requireSafeAncestors(base.toRealPath());
            });
            extracted = extractLib(base);
            assertFalse(inside(extracted, base), "a base whose ancestor others can rename into is never used");

            Files.setPosixFilePermissions(shared, PosixFilePermissions.fromString("rwxr-xr-x"));
            NativeExtractionDir.requireSafeAncestors(base.toRealPath());
            assertFalse(NativeExtractionDir.sticky(shared));
        } finally {
            if (extracted != null) {
                deleteTree(extracted.getParent());
            }
            deleteTree(root);
        }
    }

    // ── POSIX private-directory enforcement ────────────────────────────────

    private static final byte[] LIB = "pretend cdylib".getBytes(StandardCharsets.UTF_8);

    private static Path extractLib(Path base) throws IOException {
        return VesperaNativeLoader.extract("native/x/libdemo.so", "libdemo.so", base,
                () -> new ByteArrayInputStream(LIB));
    }

    private static boolean posix() {
        return FileSystems.getDefault().supportedFileAttributeViews().contains("posix");
    }

    /**
     * {@code path} lies in {@code dir}, as written or resolved (the loader
     * extracts through the real path of the base: {@code /var} vs
     * {@code /private/var} on macOS, 8.3 short names on Windows).
     */
    private static boolean inside(Path path, Path dir) throws IOException {
        return path.startsWith(dir) || (Files.exists(dir) && path.startsWith(dir.toRealPath()));
    }

    /**
     * A symbolic link in the MIDDLE of the configured base (its last
     * component is a real private directory): the ancestors are checked on
     * the resolved chain, so the library must also be extracted and loaded
     * through that chain, never by name through the link (which a user able
     * to write the link's directory could swap after the digest check).
     */
    @Test
    void aSymlinkInsideTheBasePathIsLoadedThroughItsResolvedTarget() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path root = Files.createTempDirectory("vespera-native-midlink-");
        try {
            Path real = Files.createDirectory(root.resolve("real"),
                    PosixFilePermissions.asFileAttribute(PosixFilePermissions.fromString("rwx------")));
            Path link = Files.createSymbolicLink(root.resolve("app"), real);
            Path base = link.resolve("native");
            NativeExtractionDir.ExtractionDir prepared = NativeExtractionDir.prepareDir(base, "vespera-native-abc");
            assertTrue(prepared.reusable(), "the resolved chain is private");
            Path expected = real.toRealPath().resolve("native").resolve("vespera-native-abc");
            assertEquals(expected, prepared.dir(), "no symbolic link left in the extraction path");
            Path lib = extractLib(base);
            assertTrue(lib.startsWith(real.toRealPath()), lib.toString());
            assertFalse(lib.startsWith(link), "never loaded by name through the link");
        } finally {
            deleteTree(root);
        }
    }

    private static void deleteFallback(Path extracted, Path base) throws IOException {
        if (!inside(extracted, base)) {
            deleteTree(extracted.getParent());
        }
    }

    @Test
    void privateDirectoriesAreCreatedOwnerOnlyAndTheLibraryReadOnly() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path root = Files.createTempDirectory("vespera-native-private-");
        try {
            Path base = root.resolve("nested").resolve("base");
            Path lib = extractLib(base);
            // The loader always extracts into base/vespera-native-<sha256 prefix>/; the base dir
            // itself is only created private.
            String hex = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(LIB));
            assertEquals(base.toRealPath().resolve("vespera-native-" + hex.substring(0, 16)), lib.getParent());
            assertEquals("rwx------", PosixFilePermissions.toString(
                    Files.getPosixFilePermissions(base)));
            assertEquals("rwx------", PosixFilePermissions.toString(
                    Files.getPosixFilePermissions(lib.getParent())));
            assertEquals("r-x------", PosixFilePermissions.toString(
                    Files.getPosixFilePermissions(lib)));
            FileTime stamp = FileTime.fromMillis(1_000_000L);
            Files.setLastModifiedTime(lib, stamp);
            assertEquals(lib, extractLib(base), "a verified-private copy is reused");
            assertEquals(stamp, Files.getLastModifiedTime(lib));
        } finally {
            deleteTree(root);
        }
    }

    @Test
    void groupOrOtherWritableBaseDirFallsBackToAFreshPrivateDir() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path base = Files.createTempDirectory("vespera-native-shared-");
        Path first = null;
        Path second = null;
        try {
            Files.setPosixFilePermissions(base, PosixFilePermissions.fromString("rwxrwxrwx"));
            assertThrows(NativeExtractionDir.UnsafeDirectoryException.class,
                    () -> NativeExtractionDir.requirePrivateDirectory(base));
            first = extractLib(base);
            second = extractLib(base);
            assertFalse(inside(first, base), "a shared base dir is never used");
            assertNotEquals(first.getParent(), second.getParent(), "no reuse across calls");
            assertArrayEquals(LIB, Files.readAllBytes(first));
            assertEquals("rwx------", PosixFilePermissions.toString(
                    Files.getPosixFilePermissions(first.getParent())));
        } finally {
            if (first != null) {
                deleteFallback(first, base);
            }
            if (second != null) {
                deleteFallback(second, base);
            }
            deleteTree(base);
        }
    }

    @Test
    void plantedHashDirWithLooseModeFallsBack() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path base = Files.createTempDirectory("vespera-native-planted-");
        Path lib = null;
        try {
            String hex = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(LIB));
            Path planted = Files.createDirectory(base.resolve("vespera-native-" + hex.substring(0, 16)));
            Files.setPosixFilePermissions(planted, PosixFilePermissions.fromString("rwxrwxrwx"));
            Files.write(planted.resolve("libdemo.so"), LIB);
            lib = extractLib(base);
            assertFalse(inside(lib, base), "a loose hash dir is not trusted even if bytes match");
            assertArrayEquals(LIB, Files.readAllBytes(lib));
        } finally {
            if (lib != null) {
                deleteFallback(lib, base);
            }
            deleteTree(base);
        }
    }

    @Test
    void symlinkedBaseDirFallsBack() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path root = Files.createTempDirectory("vespera-native-symlink-");
        Path lib = null;
        try {
            Path real = Files.createDirectory(root.resolve("real"),
                    PosixFilePermissions.asFileAttribute(PosixFilePermissions.fromString("rwx------")));
            Path link = Files.createSymbolicLink(root.resolve("link"), real);
            assertThrows(NativeExtractionDir.UnsafeDirectoryException.class,
                    () -> NativeExtractionDir.requirePrivateDirectory(link));
            lib = extractLib(link);
            assertFalse(inside(lib, link));
            assertFalse(inside(lib, real));
            try (var left = Files.list(real)) {
                assertEquals(0, left.count(), "nothing is written through the symlink");
            }
        } finally {
            if (lib != null) {
                deleteFallback(lib, root);
            }
            deleteTree(root);
        }
    }

    @Test
    void extractionIsContentAddressedAndReusedAcrossCalls() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-cas-");
        try {
            byte[] content = "pretend cdylib v1".getBytes(StandardCharsets.UTF_8);
            AtomicInteger opens = new AtomicInteger();
            VesperaNativeLoader.ResourceOpener opener = () -> {
                opens.incrementAndGet();
                return new ByteArrayInputStream(content);
            };

            Path first = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base, opener);
            String hex = HexFormat.of().formatHex(
                    MessageDigest.getInstance("SHA-256").digest(content));
            assertEquals(base.toRealPath().resolve("vespera-native-" + hex.substring(0, 16)).resolve("demo.dll"),
                    first);
            assertArrayEquals(content, Files.readAllBytes(first));
            assertEquals(2, opens.get(), "fresh extraction hashes, then copies");
            assertEquals(1, countEntries(first.getParent()), "no temp file left behind");

            FileTime stamp = FileTime.fromMillis(1_000_000L);
            Files.setLastModifiedTime(first, stamp);
            Path second = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base, opener);
            assertEquals(first, second);
            assertEquals(3, opens.get(), "a verified copy is reused after hashing only");
            assertEquals(stamp, Files.getLastModifiedTime(second), "reused file is not rewritten");

            byte[] other = "pretend cdylib v2".getBytes(StandardCharsets.UTF_8);
            Path third = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(other));
            assertNotEquals(first.getParent(), third.getParent(),
                    "different content gets a different directory");
        } finally {
            deleteTree(base);
        }
    }

    @Test
    void corruptedCachedCopyIsReplaced() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-corrupt-");
        try {
            byte[] content = "good bytes".getBytes(StandardCharsets.UTF_8);
            Path target = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(content));
            // POSIX publishes the library owner read/execute only.
            assertTrue(target.toFile().setWritable(true, true) || !posix());
            Files.writeString(target, "tampered");

            Path again = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(content));

            assertEquals(target, again);
            assertArrayEquals(content, Files.readAllBytes(again));
        } finally {
            deleteTree(base);
        }
    }

    @Test
    void concurrentExtractionsConvergeOnOneVerifiedFile() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-race-");
        ExecutorService pool = Executors.newFixedThreadPool(8);
        try {
            byte[] content = new byte[512 * 1024];
            new Random(42).nextBytes(content);
            CountDownLatch start = new CountDownLatch(1);
            List<Future<Path>> results = new ArrayList<>();
            for (int i = 0; i < 8; i++) {
                results.add(pool.submit(() -> {
                    start.await();
                    return VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                            () -> new ByteArrayInputStream(content));
                }));
            }
            start.countDown();
            Path expected = results.get(0).get();
            for (Future<Path> result : results) {
                assertEquals(expected, result.get());
            }
            assertArrayEquals(content, Files.readAllBytes(expected));
            assertEquals(1, countEntries(expected.getParent()), "losers clean up their temp files");
        } finally {
            pool.shutdownNow();
            deleteTree(base);
        }
    }

    @Test
    void unusableBaseDirFallsBackToAFreshTempDir() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-unusable-");
        try {
            Path file = Files.writeString(base.resolve("not-a-dir"), "x");
            // POSIX and Windows alike: anything short of a verified-private
            // dir (here: not a directory at all) degrades to a fresh temp dir.
            Path lib = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", file,
                    () -> new ByteArrayInputStream(new byte[] {1}));
            assertFalse(inside(lib, base));
            deleteFallback(lib, base);
        } finally {
            deleteTree(base);
        }
    }

    // ── Windows (ACL) directory checks ────────────────────────────────────

    private record Principal(String getName) implements java.nio.file.attribute.UserPrincipal {}

    private static java.nio.file.attribute.AclEntry allow(
            java.nio.file.attribute.UserPrincipal who,
            java.util.Set<java.nio.file.attribute.AclEntryFlag> flags,
            java.nio.file.attribute.AclEntryPermission... perms) {
        return java.nio.file.attribute.AclEntry.newBuilder()
                .setType(java.nio.file.attribute.AclEntryType.ALLOW)
                .setPrincipal(who)
                .setFlags(flags)
                .setPermissions(perms)
                .build();
    }

    @Test
    void aclProblemFlagsWriteAccessForUntrustedPrincipalsOnly() {
        var me = new Principal("HOST\\me");
        var users = new Principal("BUILTIN\\Users");
        var read = java.nio.file.attribute.AclEntryPermission.READ_DATA;
        var write = java.nio.file.attribute.AclEntryPermission.WRITE_DATA;
        var append = java.nio.file.attribute.AclEntryPermission.APPEND_DATA;
        java.util.Set<java.nio.file.attribute.AclEntryFlag> none = java.util.Set.of();
        java.util.function.Predicate<java.nio.file.attribute.UserPrincipal> trusted =
                p -> p.equals(me) || NativeExtractionDir.isWellKnownAdmin(p);

        assertNull(NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write),
                allow(new Principal("NT AUTHORITY\\SYSTEM"), none, write),
                allow(new Principal("BUILTIN\\Administrators"), none, write),
                allow(users, none, read),
                // Inherit-only (applies to children only, e.g. CREATOR OWNER).
                allow(new Principal("CREATOR OWNER"), java.util.Set.of(
                        java.nio.file.attribute.AclEntryFlag.INHERIT_ONLY), write),
                // An app-container / capability SID: no account can log on as it.
                allow(new Principal("S-1-15-2-1"), none, write)), trusted, List::of));
        // An unresolvable domain-account SID may log on later: its write rights count.
        String unresolved = NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write),
                allow(new Principal("S-1-5-21-1-2-3-1001"), none, write)), trusted, List::of);
        assertTrue(unresolved != null && unresolved.contains("S-1-5-21-1-2-3-1001"), unresolved);
        assertNull(NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write),
                allow(new Principal("S-1-5-21-1-2-3-1001"), none, read)), trusted, List::of),
                "read-only rights of an unresolved SID are fine");
        // The same stale SID inherited from the parent (%TEMP%) is the normal state of a
        // domain-joined machine: not refused, so the directory is still reused.
        var stale = new Principal("S-1-5-21-1-2-3-1001");
        var parent = List.of(allow(stale, none, write));
        assertNull(NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write), allow(stale, none, write)), trusted, () -> parent),
                "an inherited unresolved write grant is not an explicit one");
        // Explicit on the directory (the parent grants only read) is refused.
        assertTrue(NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write), allow(stale, none, write)), trusted,
                () -> List.of(allow(stale, none, read))) != null,
                "an unresolved write the parent grants only read is explicit");
        // A named principal inherited with write is still refused (unchanged rule).
        assertTrue(NativeExtractionDir.aclProblem(List.of(allow(users, none, write)), trusted, () -> parent) != null);
        String problem = NativeExtractionDir.aclProblem(List.of(
                allow(me, none, write), allow(users, none, read, append)), trusted, List::of);
        assertTrue(problem != null && problem.contains("BUILTIN\\Users"), problem);
        assertTrue(NativeExtractionDir.aclProblem(List.of(java.nio.file.attribute.AclEntry.newBuilder()
                .setType(java.nio.file.attribute.AclEntryType.DENY).setPrincipal(users)
                .setPermissions(write).build()), trusted, List::of) == null, "DENY entries are ignored");
    }

    @Test
    @org.junit.jupiter.api.condition.EnabledOnOs(org.junit.jupiter.api.condition.OS.WINDOWS)
    void windowsReusesAnOwnedPrivateDirAndFallsBackWhenOthersMayWrite() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-acl-");
        try {
            NativeExtractionDir.ExtractionDir owned = NativeExtractionDir.prepareDir(base, "vespera-native-abc");
            assertTrue(owned.reusable(), "a fresh per-user temp dir is private");
            assertEquals(base.toRealPath().resolve("vespera-native-abc"), owned.dir());

            // Plant: grant Everyone write on the predictable hash directory.
            var view = Files.getFileAttributeView(owned.dir(),
                    java.nio.file.attribute.AclFileAttributeView.class);
            java.nio.file.attribute.UserPrincipal everyone;
            try {
                everyone = base.getFileSystem().getUserPrincipalLookupService()
                        .lookupPrincipalByGroupName("Everyone");
            } catch (IOException localised) {
                org.junit.jupiter.api.Assumptions.abort("no 'Everyone' group on this Windows locale");
                return;
            }
            List<java.nio.file.attribute.AclEntry> acl = new ArrayList<>(view.getAcl());
            acl.add(0, allow(everyone, java.util.Set.of(),
                    java.nio.file.attribute.AclEntryPermission.WRITE_DATA,
                    java.nio.file.attribute.AclEntryPermission.APPEND_DATA));
            view.setAcl(acl);

            NativeExtractionDir.ExtractionDir fallback =
                    NativeExtractionDir.prepareDir(base, "vespera-native-abc");
            assertFalse(fallback.reusable());
            assertFalse(inside(fallback.dir(), base), "a fresh, randomly named directory");
            Files.deleteIfExists(fallback.dir());
        } finally {
            deleteTree(base);
        }
    }

    @Test
    void freshDirectoriesAreSweptWhenOldAndHoldOnlyFilesTheSweepOwns() throws Exception {
        Path tmp = Files.createTempDirectory("vespera-native-sweep-");
        try {
            long now = System.currentTimeMillis();
            FileTime old = FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000);
            // An old fresh directory with one copy inside (a JVM that exited).
            Path stale = Files.createDirectories(tmp.resolve("vespera-native-4711"));
            Path staleDll = Files.writeString(stale.resolve("demo.dll"), "x");
            // A subdirectory inside is never a copy the sweep deletes (only regular files it
            // owns are), so the directory that holds it stays.
            Path nested = Files.createDirectories(tmp.resolve("vespera-native-4712"));
            Files.writeString(Files.createDirectories(nested.resolve("still-in-use")).resolve("held"), "x");
            Path young = Files.createDirectories(tmp.resolve("vespera-native-4713"));
            Path foreign = Files.createDirectories(tmp.resolve("vespera-native-notes"));
            for (Path p : new Path[] {stale, staleDll, nested, foreign}) {
                Files.setLastModifiedTime(p, old);
            }

            assertEquals(1, NativeExtractionSweep.sweep(tmp, now));
            assertTrue(Files.notExists(stale), "the old fresh directory and its copy are removed");
            assertTrue(Files.isDirectory(nested), "a directory that still holds a subdirectory stays");
            assertTrue(Files.isDirectory(young), "a young directory is left to its JVM");
            assertTrue(Files.isDirectory(foreign), "a name that is not a fresh extraction is left");
            assertEquals(0, NativeExtractionSweep.sweep(tmp.resolve("missing"), now));
        } finally {
            deleteTree(tmp);
        }
    }

    @Test
    void aRefusedFileDeleteKeepsItsFreshDirectoryPosix() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path tmp = Files.createTempDirectory("vespera-native-refused-");
        try {
            long now = System.currentTimeMillis();
            FileTime old = FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000);
            Path stale = Files.createDirectories(tmp.resolve("vespera-native-4721"));
            Path dll = Files.writeString(stale.resolve("demo.dll"), "x");
            Files.setLastModifiedTime(stale, old);
            // Without write permission on the directory no file in it can be deleted.
            Files.setPosixFilePermissions(stale, PosixFilePermissions.fromString("r-xr-xr-x"));
            try {
                assumeFalse(Files.isWritable(stale), "root can delete anything: nothing is refused");
                assertEquals(0, NativeExtractionSweep.sweep(tmp, now),
                        "the directory is not removed while its file is held");
                assertTrue(Files.exists(dll), "a refused file delete leaves the file in place");
                assertTrue(Files.isDirectory(stale), "the directory survives with its file");
            } finally {
                Files.setPosixFilePermissions(stale, PosixFilePermissions.fromString("rwx------"));
            }
        } finally {
            deleteTree(tmp);
        }
    }

    @Test
    void legacyCleanupDeletesOnlyOldLegacyNamedFiles() throws Exception {
        Path tmp = Files.createTempDirectory("vespera-native-legacy-");
        String oldFlag = System.getProperty("vespera.native.cleanupLegacy");
        try {
            long now = System.currentTimeMillis();
            FileTime old = FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000);
            Path oldDll = Files.writeString(tmp.resolve("vespera-123456789.dll"), "x");
            Path oldSo = Files.writeString(tmp.resolve("vespera-42.so"), "x");
            Path youngDll = Files.writeString(tmp.resolve("vespera-987.dll"), "x");
            Path foreign = Files.writeString(tmp.resolve("vespera-notes.txt"), "x");
            Path casDir = Files.createDirectories(tmp.resolve("vespera-native-0123456789abcdef"));
            for (Path p : new Path[] {oldDll, oldSo, foreign, casDir}) {
                Files.setLastModifiedTime(p, old);
            }

            System.setProperty("vespera.native.cleanupLegacy", "false");
            assertEquals(0, NativeExtractionSweep.cleanupLegacyExtractions(tmp, now));
            System.clearProperty("vespera.native.cleanupLegacy");

            assertEquals(2, NativeExtractionSweep.cleanupLegacyExtractions(tmp, now));
            assertTrue(Files.notExists(oldDll));
            assertTrue(Files.notExists(oldSo));
            assertTrue(Files.exists(youngDll));
            assertTrue(Files.exists(foreign));
            assertTrue(Files.isDirectory(casDir));
            assertEquals(0, NativeExtractionSweep.cleanupLegacyExtractions(tmp.resolve("missing"), now));
        } finally {
            restoreProperty("vespera.native.cleanupLegacy", oldFlag);
            deleteTree(tmp);
        }
    }

    /** Another user's old legacy-named file is never deleted (the owner check is on). */
    @Test
    void legacyCleanupKeepsAnotherOwnersOldLegacyFile() throws Exception {
        Path tmp = Files.createTempDirectory("vespera-native-legacy-owner-");
        try {
            long now = System.currentTimeMillis();
            Path foreign = Files.writeString(tmp.resolve("vespera-77.dll"), "x");
            Files.setLastModifiedTime(foreign,
                    FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000));
            UserPrincipal someoneElse = new UserPrincipal() {
                @Override
                public String getName() {
                    return "someone-else";
                }
            };

            assertEquals(0, NativeExtractionSweep.cleanupLegacyExtractions(tmp, now,
                    dir -> Files.newDirectoryStream(dir, "vespera-*"), someoneElse));
            assertTrue(Files.exists(foreign), "a file of another owner is not ours to delete");
        } finally {
            deleteTree(tmp);
        }
    }

    /** A link named like a legacy file is neither followed nor deleted; its target survives. */
    @Test
    void legacyCleanupNeverFollowsOrDeletesALegacyNamedLink() throws Exception {
        assumeTrue(FileSystems.getDefault().supportedFileAttributeViews().contains("posix"),
                "symbolic links: POSIX only");
        Path tmp = Files.createTempDirectory("vespera-native-legacy-link-");
        Path victimDir = Files.createTempDirectory("vespera-native-legacy-victim-");
        try {
            long now = System.currentTimeMillis();
            FileTime old = FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000);
            Path victim = Files.writeString(victimDir.resolve("victim.dll"), "keep me");
            Files.setLastModifiedTime(victim, old);
            Path link = Files.createSymbolicLink(tmp.resolve("vespera-77.dll"), victim);
            Files.setLastModifiedTime(link, old);

            assertEquals(0, NativeExtractionSweep.cleanupLegacyExtractions(tmp, now,
                    dir -> Files.newDirectoryStream(dir, "vespera-*"), VesperaNativeLoader.currentUser()));
            assertTrue(Files.isSymbolicLink(link), "the link is kept");
            assertEquals("keep me", Files.readString(victim));
        } finally {
            deleteTree(tmp);
            deleteTree(victimDir);
        }
    }
    /**
     * A listing that fails while it is read ends the post-load cleanup with a zero count:
     * the exception must not escape the library load (loadBundled runs it after System.load).
     */
    @Test
    void legacyCleanupAbandonsAListingThatFailsWhileReadWithoutThrowing() {
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        assertEquals(0, NativeExtractionSweep.cleanupLegacyExtractions(
                tmp, System.currentTimeMillis(), dir -> NativeExtractionSweepTest.failingListing()));
    }

    private static long countEntries(Path dir) throws IOException {
        try (var entries = Files.list(dir)) {
            return entries.count();
        }
    }

    private static void assertDetection(
            String osProperty,
            String archProperty,
            String expectedOs,
            String expectedArch,
            String expectedFilename) throws Exception {
        System.setProperty("os.name", osProperty);
        System.setProperty("os.arch", archProperty);
        assertEquals(expectedOs, invokeString(VesperaNativeLoader.class, "detectOs"));
        assertEquals(expectedArch, invokeString(VesperaNativeLoader.class, "detectArch"));
        assertEquals(expectedFilename,
                invokeString(VesperaNativeLoader.class, "mapLibraryName", expectedOs, "demo"));
    }

    private static String invokeString(Class<?> type, String name, Object... args) throws Exception {
        Class<?>[] parameterTypes = new Class<?>[args.length];
        for (int i = 0; i < args.length; i++) {
            parameterTypes[i] = String.class;
        }
        Method method = type.getDeclaredMethod(name, parameterTypes);
        method.setAccessible(true);
        return (String) method.invoke(null, args);
    }

    private static Throwable invokeChildLoadBundled(ClassLoader loader, String libraryName)
            throws Exception {
        Class<?> childLoader = Class.forName(
                "com.devfive.vespera.bridge.VesperaNativeLoader", true, loader);
        Method loadBundled = childLoader.getDeclaredMethod("loadBundled", String.class);
        loadBundled.setAccessible(true);
        InvocationTargetException invocation = assertThrows(
                InvocationTargetException.class,
                () -> loadBundled.invoke(null, libraryName));
        return invocation.getCause();
    }

    private static URL mainClassesUrl() {
        return VesperaBridge.class.getProtectionDomain().getCodeSource().getLocation();
    }

    private static void restoreProperty(String name, String value) {
        if (value == null) {
            System.clearProperty(name);
        } else {
            System.setProperty(name, value);
        }
    }

    private static void deleteTree(Path root) throws IOException {
        if (!Files.exists(root)) {
            return;
        }
        try (var paths = Files.walk(root)) {
            for (Path path : paths.sorted(Comparator.reverseOrder()).toList()) {
                Files.delete(path);
            }
        }
    }

    private static class ChildFirstLoader extends URLClassLoader {
        ChildFirstLoader(URL[] urls) {
            super(urls, VesperaNativeLoaderTest.class.getClassLoader());
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.equals("com.devfive.vespera.bridge.VesperaBridge")
                    || name.startsWith("com.devfive.vespera.bridge.VesperaNativeLoader")
                    || name.startsWith("com.devfive.vespera.bridge.BridgeLog")
                    || name.startsWith("com.devfive.vespera.bridge.CurrentUser")
                    || name.startsWith("com.devfive.vespera.bridge.NativePlatformDetector")
                    || name.startsWith("com.devfive.vespera.bridge.NativeExtractionSweep")
                    || name.startsWith("com.devfive.vespera.bridge.NativeExtractionDir")
                    || name.startsWith("com.devfive.vespera.bridge.StaleSidecarNote")
                    || name.startsWith("com.devfive.vespera.bridge.NativeCacheSweep")
                    || name.startsWith("com.devfive.vespera.bridge.BundledNativeIndex")
                    || name.startsWith("com.devfive.vespera.bridge.NativeDigestSidecar")
                    || name.startsWith("com.devfive.vespera.bridge.UserDirectoryName")) {
                synchronized (getClassLoadingLock(name)) {
                    Class<?> loaded = findLoadedClass(name);
                    if (loaded == null) {
                        loaded = findClass(name);
                    }
                    if (resolve) {
                        resolveClass(loaded);
                    }
                    return loaded;
                }
            }
            return super.loadClass(name, resolve);
        }
    }
}
