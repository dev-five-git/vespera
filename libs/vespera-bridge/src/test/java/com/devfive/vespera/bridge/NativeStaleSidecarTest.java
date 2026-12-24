package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.LoaderTestSupport.crc32;
import static com.devfive.vespera.bridge.LoaderTestSupport.deleteTree;
import static com.devfive.vespera.bridge.LoaderTestSupport.legacySidecar;
import static com.devfive.vespera.bridge.LoaderTestSupport.pluginSidecar;
import static com.devfive.vespera.bridge.LoaderTestSupport.sha256;
import static com.devfive.vespera.bridge.LoaderTestSupport.sha256Hex;
import static com.devfive.vespera.bridge.LoaderTestSupport.warningsDuring;
import static com.devfive.vespera.bridge.LoaderTestSupport.writeJar;
import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.net.JarURLConnection;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.jar.JarFile;
import java.util.zip.CRC32;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * A {@code .sha256} sidecar that no longer describes the bundled library (it was signed,
 * stripped or repackaged after the sidecar was written) must never decide which bytes are
 * loaded: neither a previous build's cached copy (warm host) nor a failed start (cold host).
 */
class NativeStaleSidecarTest {

    private static final String RESOURCE = "native/x/demo.dll";
    /** The build the sidecar was written for, and the (same length) library the JAR really holds. */
    private static final byte[] OLD = "library build ONE, before signing".getBytes(StandardCharsets.UTF_8);
    private static final byte[] NEW = "library build TWO, after signing!".getBytes(StandardCharsets.UTF_8);

    /** What {@code loadBundled} does between finding the resource and {@code System.load}. */
    private static Path extract(ClassLoader loader, Path base, AtomicInteger opens) throws IOException {
        NativeDigestSidecar.BundledDigest sidecar =
                NativeDigestSidecar.read(NativeDigestSidecar.locate(loader, RESOURCE).url(), RESOURCE);
        return VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, () -> {
            opens.incrementAndGet();
            return loader.getResourceAsStream(RESOURCE);
        }, sidecar).library();
    }

    /** A class loader over a JAR ({@code jar == true}) or a directory holding the library and its sidecar. */
    private static URLClassLoader classpath(Path dir, boolean jar, byte[] library, String sidecar) throws IOException {
        Path root;
        if (jar) {
            root = dir.resolve("app-" + System.nanoTime() + ".jar");
            writeJar(root, Map.of(RESOURCE, library, RESOURCE + ".sha256", sidecar.getBytes(StandardCharsets.UTF_8)));
        } else {
            root = Files.createDirectories(dir.resolve("classes-" + System.nanoTime()));
            Path lib = root.resolve(RESOURCE);
            Files.createDirectories(lib.getParent());
            Files.write(lib, library);
            Files.writeString(root.resolve(RESOURCE + ".sha256"), sidecar);
        }
        return new URLClassLoader(new URL[] {root.toUri().toURL()}, null);
    }

    private static String staleSidecar(boolean withCrossCheck) throws Exception {
        return withCrossCheck ? pluginSidecar(OLD, "demo.dll") : legacySidecar(OLD, "demo.dll");
    }

    @Test
    void theTwoBuildsHaveTheSameLength() {
        assertEquals(OLD.length, NEW.length, "the size check alone must not be what catches the stale sidecar");
        assertNotEquals(crc32(OLD), crc32(NEW));
    }

    /**
     * Warm host: the previous build is cached under the digest the stale sidecar names. The
     * library the classpath holds now is the one extracted and returned.
     */
    @ParameterizedTest(name = "jar={0} crossCheckLine={1}")
    @CsvSource({"true,true", "true,false", "false,true", "false,false"})
    void warmCacheNeverServesThePreviousBuild(boolean jar, boolean withCrossCheck) throws Exception {
        Path dir = Files.createTempDirectory("vespera-stale-warm-");
        try {
            Path base = dir.resolve("base");
            Path cachedOld = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base,
                    () -> new ByteArrayInputStream(OLD)).library();
            assertEquals("vespera-native-" + sha256Hex(OLD).substring(0, 16),
                    cachedOld.getParent().getFileName().toString());

            try (URLClassLoader loader = classpath(dir, jar, NEW, staleSidecar(withCrossCheck))) {
                Path[] loaded = new Path[1];
                List<String> warnings = warningsDuring(() -> loaded[0] = extract(loader, base, new AtomicInteger()));
                assertArrayEquals(NEW, Files.readAllBytes(loaded[0]), "the bundled library, not the cached build");
                assertEquals("vespera-native-" + sha256Hex(NEW).substring(0, 16),
                        loaded[0].getParent().getFileName().toString());
                assertArrayEquals(OLD, Files.readAllBytes(cachedOld), "the other build's copy is left alone");
                if (jar) {
                    assertEquals(1, warnings.size(), warnings.toString());
                    assertTrue(warnings.get(0).contains("stale digest sidecar " + RESOURCE + ".sha256"),
                            warnings.get(0));
                } else {
                    // A directory has no entry metadata to check a sidecar against: it is not used.
                    assertEquals(List.of(), warnings);
                }
            }
        } finally {
            deleteTree(dir);
        }
    }

    /** Cold host: nothing cached. The start does not fail, and nothing is published under the stale digest. */
    @ParameterizedTest(name = "jar={0} crossCheckLine={1}")
    @CsvSource({"true,true", "true,false", "false,true", "false,false"})
    void coldCacheExtractsTheBundledLibraryInsteadOfFailing(boolean jar, boolean withCrossCheck) throws Exception {
        Path dir = Files.createTempDirectory("vespera-stale-cold-");
        try {
            Path base = dir.resolve("base");
            try (URLClassLoader loader = classpath(dir, jar, NEW, staleSidecar(withCrossCheck))) {
                Path[] loaded = new Path[1];
                List<String> warnings = warningsDuring(() -> loaded[0] = extract(loader, base, new AtomicInteger()));
                assertArrayEquals(NEW, Files.readAllBytes(loaded[0]));
                assertEquals(jar ? 1 : 0, warnings.size(), warnings.toString());
                Path staleDir = base.resolve("vespera-native-" + sha256Hex(OLD).substring(0, 16));
                assertFalse(Files.exists(staleDir.resolve("demo.dll")), "nothing published under the stale digest");
                if (Files.isDirectory(staleDir)) {
                    try (var entries = Files.list(staleDir)) {
                        // Only the note that spares the next start the extraction (a
                        // digest-only sidecar, which is found stale by extracting).
                        assertEquals(List.of("demo.dll" + StaleSidecarNote.SUFFIX),
                                entries.map(entry -> entry.getFileName().toString()).toList(),
                                "no temp copy left behind");
                    }
                }
                // The next start is an ordinary warm start of the right build.
                assertEquals(loaded[0], extract(loader, base, new AtomicInteger()));
            }
        } finally {
            deleteTree(dir);
        }
    }

    /**
     * A stale digest-only sidecar is found by extracting the library. That one
     * read of the resource is all a cold start does (the extracted bytes are
     * published under their own digest, not read again), and every later start
     * reads it once to hash it, like a JAR without a sidecar, and writes
     * nothing: before, each start read it twice and wrote it out once.
     */
    @Test
    void aStaleDigestOnlySidecarCostsNoSecondReadAndNoRewritePerStart() throws Exception {
        Path dir = Files.createTempDirectory("vespera-stale-cost-");
        try {
            Path base = dir.resolve("base");
            try (URLClassLoader loader = classpath(dir, true, NEW, staleSidecar(false))) {
                AtomicInteger cold = new AtomicInteger();
                Path[] loaded = new Path[1];
                assertEquals(1, warningsDuring(() -> loaded[0] = extract(loader, base, cold)).size());
                assertArrayEquals(NEW, Files.readAllBytes(loaded[0]));
                assertEquals(base.toRealPath().resolve("vespera-native-" + sha256Hex(NEW).substring(0, 16)),
                        loaded[0].getParent(), "published under the digest of the bytes the JAR holds");
                assertEquals(1, cold.get(), "the extracted bytes are published, not read again");

                Path staleDir = base.toRealPath().resolve("vespera-native-" + sha256Hex(OLD).substring(0, 16));
                Path note = staleDir.resolve("demo.dll" + StaleSidecarNote.SUFFIX);
                assertTrue(Files.isRegularFile(note), "the stale sidecar is noted");
                java.nio.file.attribute.FileTime staleDirTime = Files.getLastModifiedTime(staleDir);
                java.nio.file.attribute.FileTime libraryTime = Files.getLastModifiedTime(loaded[0]);

                AtomicInteger warm = new AtomicInteger();
                List<String> warnings = warningsDuring(() -> assertEquals(loaded[0], extract(loader, base, warm)));
                assertEquals(1, warm.get(), "one read to hash the resource, as without a sidecar");
                assertEquals(1, warnings.size(), "the stale sidecar is still reported on every start");
                assertEquals(staleDirTime, Files.getLastModifiedTime(staleDir), "nothing was written there again");
                assertEquals(libraryTime, Files.getLastModifiedTime(loaded[0]));

                // The note is keyed on the JAR entry: another library under the same
                // sidecar is judged afresh (extracted once, then noted in turn).
                Files.writeString(note, "size=1 crc32=00000000\n");
                AtomicInteger other = new AtomicInteger();
                assertEquals(loaded[0], extract(loader, base, other));
                assertEquals(1, other.get(), "extracted once; the copy cached under its digest is reused");
                assertEquals("size=" + NEW.length + " crc32=" + String.format("%08x", crc32(NEW)) + "\n",
                        Files.readString(note));
            }
        } finally {
            deleteTree(dir);
        }
    }

    /** An accurate digest-only sidecar is never noted, and a note cannot be forged into trust. */
    @Test
    void aNoteOnlyEverMakesTheLoaderHashTheResource() throws Exception {
        Path dir = Files.createTempDirectory("vespera-stale-note-");
        try {
            Path base = dir.resolve("base");
            try (URLClassLoader loader = classpath(dir, true, NEW, legacySidecar(NEW, "demo.dll"))) {
                AtomicInteger opens = new AtomicInteger();
                Path library = extract(loader, base, opens);
                assertEquals(1, opens.get());
                Path note = library.resolveSibling("demo.dll" + StaleSidecarNote.SUFFIX);
                assertFalse(Files.exists(note));
                // A note next to a verified copy changes nothing: the copy is checked first.
                Files.writeString(note, "size=" + NEW.length + " crc32=" + String.format("%08x", crc32(NEW)) + "\n");
                assertEquals(List.of(), warningsDuring(() -> assertEquals(library, extract(loader, base, opens))));
                assertEquals(1, opens.get(), "the warm start still reads nothing");
                // Without the copy, the note sends the start down the hashing path, which
                // extracts the library the JAR holds: the same bytes, verified.
                Files.delete(library);
                assertEquals(library, extract(loader, base, opens));
                assertArrayEquals(NEW, Files.readAllBytes(library));
            }
        } finally {
            deleteTree(dir);
        }
    }

    /** A sidecar that does describe the JAR entry keeps the fast warm start, with or without the cross-check line. */
    @ParameterizedTest(name = "crossCheckLine={0}")
    @ValueSource(booleans = {true, false})
    void anAccurateSidecarInAJarStillSparesTheWarmStartTheResource(boolean withCrossCheck) throws Exception {
        Path dir = Files.createTempDirectory("vespera-fresh-sidecar-");
        try {
            Path base = dir.resolve("base");
            String sidecar = withCrossCheck ? pluginSidecar(NEW, "demo.dll") : legacySidecar(NEW, "demo.dll");
            try (URLClassLoader loader = classpath(dir, true, NEW, sidecar)) {
                AtomicInteger opens = new AtomicInteger();
                Path[] loaded = new Path[2];
                List<String> warnings = warningsDuring(() -> {
                    loaded[0] = extract(loader, base, opens);
                    assertEquals(1, opens.get(), "cold: the resource is read once");
                    loaded[1] = extract(loader, base, opens);
                });
                assertEquals(1, opens.get(), "warm: the resource is never opened");
                assertEquals(loaded[0], loaded[1]);
                assertArrayEquals(NEW, Files.readAllBytes(loaded[1]));
                assertEquals(List.of(), warnings);
            }
        } finally {
            deleteTree(dir);
        }
    }

    @Test
    void sidecarIsTrustedOnlyAgainstTheEntryTheJarRecords() throws Exception {
        Map<String, String> sidecars = Map.of(
                "accurate", pluginSidecar(NEW, "demo.dll"),
                "legacy", legacySidecar(NEW, "demo.dll"),
                "stale", pluginSidecar(OLD, "demo.dll"),
                "otherSize", sha256Hex(NEW) + "  demo.dll\n# vespera-native size=1 crc32="
                        + String.format("%08x", crc32(NEW)) + "\n");
        java.util.function.Function<String, NativeDigestSidecar.Parsed> parse = name ->
                NativeDigestSidecar.parse(new ByteArrayInputStream(
                        sidecars.get(name).getBytes(StandardCharsets.UTF_8)));
        java.util.function.Function<String, NativeDigestSidecar.BundledDigest> read = name ->
                NativeDigestSidecar.trusted(parse.apply(name), RESOURCE, NEW.length, crc32(NEW));

        NativeDigestSidecar.BundledDigest accurate = read.apply("accurate");
        assertNotNull(accurate);
        assertArrayEquals(sha256(NEW), accurate.sha256());
        assertEquals(NEW.length, accurate.size());
        assertEquals(crc32(NEW), accurate.crc());
        // Without the cross-check line the entry's CRC-32 still travels to the loader.
        assertEquals(crc32(NEW), read.apply("legacy").crc());

        assertEquals(1, warningsDuring(() -> assertNull(read.apply("stale"))).size());
        assertEquals(1, warningsDuring(() -> assertNull(read.apply("otherSize"))).size());
        // No entry metadata (a directory, an unusual URL): never trusted, nothing to warn about.
        assertEquals(List.of(), warningsDuring(() -> assertNull(
                NativeDigestSidecar.trusted(parse.apply("accurate"), RESOURCE, -1, -1))));
    }

    @ParameterizedTest
    @ValueSource(strings = {
        "# vespera-native size=12", "# vespera-native crc32=0a0b0c0d", "# vespera-native size=x crc32=0a0b0c0d",
        "# vespera-native size=12 crc32=zz", "# vespera-native size=12 crc32=1ffffffff",
        "# vespera-native size=-1 crc32=0a0b0c0d", "#vespera-native size=12 crc32=0a0b0c0d", "# other tool",
    })
    void malformedCrossCheckLineLeavesADigestOnlySidecar(String line) throws Exception {
        String text = sha256Hex(NEW) + "  demo.dll\n" + line + "\n";
        NativeDigestSidecar.Parsed parsed = NativeDigestSidecar.parse(
                new ByteArrayInputStream(text.getBytes(StandardCharsets.UTF_8)));
        assertNotNull(parsed);
        assertArrayEquals(sha256(NEW), parsed.sha256());
        assertEquals(-1, parsed.size());
        assertEquals(-1, parsed.crc());
    }

    @Test
    void crossCheckLineIsParsed() throws Exception {
        NativeDigestSidecar.Parsed parsed = NativeDigestSidecar.parse(
                new ByteArrayInputStream(pluginSidecar(NEW, "demo.dll").getBytes(StandardCharsets.UTF_8)));
        assertEquals(NEW.length, parsed.size());
        assertEquals(crc32(NEW), parsed.crc());
    }

    /** L4(a): reading the sidecar and the entry metadata must not leave a handle on the application JAR behind. */
    @Test
    void theSidecarIsReadWithoutKeepingTheJarOpen() throws Exception {
        Path dir = Files.createTempDirectory("vespera-entry-");
        try {
            Path jar = dir.resolve("app.jar");
            writeJar(jar, Map.of(RESOURCE, NEW, RESOURCE + ".sha256",
                    legacySidecar(NEW, "demo.dll").getBytes(StandardCharsets.UTF_8)));
            URL entryUrl = java.net.URI.create("jar:" + jar.toUri() + "!/" + RESOURCE).toURL();
            AtomicBoolean closed = new AtomicBoolean();
            AtomicBoolean cachingRequested = new AtomicBoolean(true);
            JarFile own = new JarFile(jar.toFile()) {
                @Override
                public void close() throws IOException {
                    closed.set(true);
                    super.close();
                }
            };
            JarURLConnection connection = new JarURLConnection(entryUrl) {
                @Override
                public JarFile getJarFile() {
                    return own;
                }

                @Override
                public void setUseCaches(boolean useCaches) {
                    cachingRequested.set(useCaches);
                    super.setUseCaches(useCaches);
                }

                @Override
                public void connect() {
                }
            };
            assertReadsNew(NativeDigestSidecar.read(connection, true, RESOURCE));
            assertFalse(cachingRequested.get(), "the shared JarFile cache is bypassed");
            assertTrue(closed.get(), "our own JarFile is closed again");

            // Any connection but the JDK's (Spring Boot's loader): its JarFile may be the one the
            // application's class loader reads from. Neither reconfigured nor closed.
            AtomicBoolean sharedClosed = new AtomicBoolean();
            JarFile shared = new JarFile(jar.toFile()) {
                @Override
                public void close() throws IOException {
                    sharedClosed.set(true);
                    super.close();
                }
            };
            try {
                JarURLConnection cached = new JarURLConnection(entryUrl) {
                    @Override
                    public JarFile getJarFile() {
                        return shared;
                    }

                    @Override
                    public void connect() {
                    }
                };
                assertReadsNew(NativeDigestSidecar.read(cached, false, RESOURCE));
                assertFalse(sharedClosed.get());
                assertTrue(cached.getUseCaches(), "left as the framework configured it");
            } finally {
                shared.close();
            }

            // End to end through a real class loader: afterwards nothing holds the file (Windows
            // refuses to delete a JAR with an open handle).
            try (URLClassLoader loader = new URLClassLoader(new URL[] {jar.toUri().toURL()}, null)) {
                assertReadsNew(NativeDigestSidecar.read(loader.getResource(RESOURCE), RESOURCE));
            }
            Files.delete(jar);
        } finally {
            deleteTree(dir);
        }
    }

    /** The digest the sidecar names, with the size and the CRC-32 the JAR records. */
    private static void assertReadsNew(NativeDigestSidecar.BundledDigest digest) throws Exception {
        assertNotNull(digest);
        assertArrayEquals(sha256(NEW), digest.sha256());
        assertEquals(NEW.length, digest.size());
        assertEquals(crc32(NEW), digest.crc());
    }

    @Test
    void aPlainFileHasNoEntryMetadata() throws Exception {
        Path dir = Files.createTempDirectory("vespera-entry-dir-");
        try (URLClassLoader loader = classpath(dir, false, NEW, pluginSidecar(NEW, "demo.dll"))) {
            assertNull(NativeDigestSidecar.read(loader.getResource(RESOURCE), RESOURCE));
            assertNull(NativeDigestSidecar.read(loader.getResource("native/x"), "native/x"));
            assertNull(NativeDigestSidecar.read(null, RESOURCE), "a loader that names no URL");
        } finally {
            deleteTree(dir);
        }
    }

    /** A SHA-256 that counts the bytes it is fed. */
    private static final class CountingDigest extends MessageDigest {
        private final MessageDigest delegate = MessageDigest.getInstance("SHA-256");
        long bytes;

        CountingDigest() throws Exception {
            super("SHA-256");
        }

        @Override
        protected void engineUpdate(byte input) {
            bytes++;
            delegate.update(input);
        }

        @Override
        protected void engineUpdate(byte[] input, int offset, int len) {
            bytes += len;
            delegate.update(input, offset, len);
        }

        @Override
        protected byte[] engineDigest() {
            return delegate.digest();
        }

        @Override
        protected void engineReset() {
            delegate.reset();
        }
    }

    /** L4(b): a cached copy of another length is rejected by its size alone, never hashed. */
    @Test
    void cachedCopyIsHashedOnlyOnceItsSizeMatches() throws Exception {
        Path dir = Files.createTempDirectory("vespera-size-first-");
        try {
            Path copy = dir.resolve("demo.dll");
            Files.write(copy, NEW);
            CountingDigest digest = new CountingDigest();
            CRC32 crc = new CRC32();

            assertFalse(VesperaNativeLoader.verifiedCachedCopy(copy, NEW.length + 1, sha256(NEW), digest, crc));
            assertEquals(0, digest.bytes, "wrong size: not read");
            assertFalse(VesperaNativeLoader.verifiedCachedCopy(dir.resolve("absent"), NEW.length, sha256(NEW),
                    digest, crc));
            assertEquals(0, digest.bytes);

            assertTrue(VesperaNativeLoader.verifiedCachedCopy(copy, NEW.length, sha256(NEW), digest, crc));
            assertEquals(NEW.length, digest.bytes);
            assertEquals(crc32(NEW), crc.getValue(), "the CRC-32 comes from the same pass");
            // Unknown size (-1): judged by the digest alone.
            assertTrue(VesperaNativeLoader.verifiedCachedCopy(copy, -1, sha256(NEW), digest, crc));
            assertFalse(VesperaNativeLoader.verifiedCachedCopy(copy, NEW.length, sha256(OLD), digest, crc));
        } finally {
            deleteTree(dir);
        }
    }
}
