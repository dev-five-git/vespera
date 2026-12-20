package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.stream.Stream;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** {@link NativeDigestSidecar} and the sidecar path of {@link VesperaNativeLoader#extractCopy}. */
class NativeDigestSidecarTest {

    private static final String RESOURCE = "native/x/demo.dll";
    private static final byte[] LIB = "pretend cdylib with a sidecar".getBytes(StandardCharsets.UTF_8);

    private static byte[] sha256(byte[] bytes) throws Exception {
        return MessageDigest.getInstance("SHA-256").digest(bytes);
    }

    private static String hex(byte[] bytes) throws Exception {
        return HexFormat.of().formatHex(sha256(bytes));
    }

    private static NativeDigestSidecar.BundledDigest readSidecar(String sidecar) {
        Map<String, byte[]> resources = Map.of(RESOURCE + ".sha256", sidecar.getBytes(StandardCharsets.UTF_8));
        return NativeDigestSidecar.read(path -> resources.containsKey(path)
                ? new ByteArrayInputStream(resources.get(path)) : null, RESOURCE, 42);
    }

    @Test
    void sidecarFormatsThatCarryADigest() throws Exception {
        String hex = hex(LIB);
        for (String sidecar : new String[] {
            hex, hex + "\n", hex + "\r\n", hex + "  demo.dll\n", hex.toUpperCase(java.util.Locale.ROOT),
            "\uFEFF" + hex + "\n", "  \n" + hex, hex + "\tdemo.dll",
        }) {
            NativeDigestSidecar.BundledDigest digest = readSidecar(sidecar);
            assertNotNull(digest, sidecar);
            assertArrayEquals(sha256(LIB), digest.sha256(), sidecar);
            assertEquals(42, digest.size());
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {
        "", "\n", "not a digest",
        // 63 / 65 hex digits
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0",
        // a non-hex character inside, or glued to the end
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef*demo.dll",
        // fullwidth / Arabic-Indic digits are not ASCII hex
        "\uFF10123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "\u0660123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\u00e9",
    })
    void malformedSidecarIsIgnored(String sidecar) {
        assertNull(readSidecar(sidecar));
    }

    @Test
    void absentSidecarIsNull() {
        assertNull(NativeDigestSidecar.read(path -> null, RESOURCE, 1));
    }

    @Test
    void warmStartWithASidecarNeverReadsTheResource() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-sidecar-");
        try {
            AtomicInteger opens = new AtomicInteger();
            VesperaNativeLoader.ResourceOpener opener = () -> {
                opens.incrementAndGet();
                return new ByteArrayInputStream(LIB);
            };
            NativeDigestSidecar.BundledDigest sidecar = new NativeDigestSidecar.BundledDigest(sha256(LIB), LIB.length);

            Path first = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener, sidecar).library();
            assertEquals(1, opens.get(), "a fresh extraction reads the resource once (hashing what it copies)");
            assertArrayEquals(LIB, Files.readAllBytes(first));
            assertEquals("vespera-native-" + hex(LIB).substring(0, 16), first.getParent().getFileName().toString(),
                    "the same content-addressed directory as without a sidecar");

            Path second = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener, sidecar).library();
            assertEquals(first, second);
            assertEquals(1, opens.get(), "a verified cached copy is reused without reading the resource");

            // Unknown jar-entry size: still verified by digest.
            NativeDigestSidecar.BundledDigest noSize = new NativeDigestSidecar.BundledDigest(sha256(LIB), -1);
            assertEquals(first, VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener, noSize).library());
            assertEquals(1, opens.get());
        } finally {
            deleteTree(base);
        }
    }

    @Test
    void tamperedCachedCopyIsReplacedFromTheResource() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-sidecar-tamper-");
        try {
            NativeDigestSidecar.BundledDigest sidecar = new NativeDigestSidecar.BundledDigest(sha256(LIB), LIB.length);
            Path target = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base,
                    () -> new ByteArrayInputStream(LIB), sidecar).library();
            target.toFile().setWritable(true, true); // POSIX publishes it owner read/execute only
            Files.write(target, "tampered bytes of the same length!!".getBytes(StandardCharsets.UTF_8));

            Path again = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base,
                    () -> new ByteArrayInputStream(LIB), sidecar).library();
            assertEquals(target, again);
            assertArrayEquals(LIB, Files.readAllBytes(again));
        } finally {
            deleteTree(base);
        }
    }

    /**
     * A sidecar that does not describe the bundled resource (a hand-edited JAR) fails the
     * extraction with an integrity error and publishes nothing; a cached copy matching the
     * stale digest is not trusted when its size differs from the resource's.
     */
    @Test
    void sidecarThatDoesNotMatchTheResourceFailsClosed() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-sidecar-stale-");
        try {
            byte[] old = "an older library build".getBytes(StandardCharsets.UTF_8);
            // A copy of the OLD build is cached under the old digest.
            Path cached = VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base,
                    () -> new ByteArrayInputStream(old)).library();
            // The JAR now carries the new library but a stale sidecar naming the old digest;
            // the jar entry size (the new library's) gives the stale sidecar away.
            NativeDigestSidecar.BundledDigest stale = new NativeDigestSidecar.BundledDigest(sha256(old), LIB.length);

            UnsatisfiedLinkError failure = assertThrows(UnsatisfiedLinkError.class,
                    () -> VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base,
                            () -> new ByteArrayInputStream(LIB), stale));
            assertTrue(failure.getMessage().contains(".sha256 sidecar"), failure.getMessage());
            assertArrayEquals(old, Files.readAllBytes(cached), "the cached copy is left as it was");
            try (Stream<Path> entries = Files.list(cached.getParent())) {
                assertEquals(1, entries.count(), "no temp file left behind");
            }

            // Without any cached copy: the same failure, nothing published.
            Path fresh = Files.createTempDirectory("vespera-native-sidecar-stale2-");
            try {
                NativeDigestSidecar.BundledDigest wrong =
                        new NativeDigestSidecar.BundledDigest(sha256(old), -1);
                assertThrows(UnsatisfiedLinkError.class, () -> VesperaNativeLoader.extractCopy(RESOURCE,
                        "demo.dll", fresh, () -> new ByteArrayInputStream(LIB), wrong));
                try (Stream<Path> dirs = Files.walk(fresh)) {
                    assertFalse(dirs.anyMatch(p -> p.getFileName().toString().equals("demo.dll")));
                }
            } finally {
                deleteTree(fresh);
            }
        } finally {
            deleteTree(base);
        }
    }

    @Test
    void resourceSizeComesFromMetadataForJarAndFileResources() throws Exception {
        Path dir = Files.createTempDirectory("vespera-native-sidecar-size-");
        try {
            Path jar = dir.resolve("natives.jar");
            writeJar(jar, Map.of(RESOURCE, LIB, RESOURCE + ".sha256", (hex(LIB) + "  demo.dll\n").getBytes()));
            Path classes = Files.createDirectories(dir.resolve("classes/native/y"));
            Files.write(classes.resolve("demo.dll"), LIB);
            try (URLClassLoader loader = new URLClassLoader(new URL[] {
                jar.toUri().toURL(), dir.resolve("classes").toUri().toURL()}, null)) {
                assertEquals(LIB.length, NativeDigestSidecar.resourceSize(loader, RESOURCE));
                assertEquals(LIB.length, NativeDigestSidecar.resourceSize(loader, "native/y/demo.dll"));
                assertEquals(-1, NativeDigestSidecar.resourceSize(loader, "native/z/missing.dll"));
                NativeDigestSidecar.BundledDigest fromJar = NativeDigestSidecar.read(
                        loader::getResourceAsStream, RESOURCE, NativeDigestSidecar.resourceSize(loader, RESOURCE));
                assertNotNull(fromJar);
                assertArrayEquals(sha256(LIB), fromJar.sha256());
            }
        } finally {
            deleteTree(dir);
        }
    }

    /**
     * Warm-start cost of {@code extractCopy} on a bundled library in a deflated JAR, with and
     * without its sidecar (opt-in: {@code -Dvespera.bench=true}). Prints {@code VESPERA_LOADER}.
     */
    @Test
    @EnabledIfSystemProperty(named = "vespera.bench", matches = "true")
    void warmStartBench() throws Exception {
        Path dir = Files.createTempDirectory("vespera-native-sidecar-bench-");
        try {
            // ~24 MiB, partly compressible like a real cdylib.
            byte[] lib = new byte[24 * 1024 * 1024];
            Random random = new Random(7);
            for (int i = 0; i < lib.length; i += 64) {
                if ((i / 64) % 3 == 0) {
                    for (int j = i; j < Math.min(lib.length, i + 64); j++) {
                        lib[j] = (byte) random.nextInt();
                    }
                }
            }
            Path jar = dir.resolve("natives.jar");
            writeJar(jar, Map.of(RESOURCE, lib, RESOURCE + ".sha256", (hex(lib) + "  demo.dll\n").getBytes()));
            Path base = dir.resolve("base");
            try (URLClassLoader loader = new URLClassLoader(new URL[] {jar.toUri().toURL()}, null)) {
                VesperaNativeLoader.ResourceOpener opener = () -> loader.getResourceAsStream(RESOURCE);
                VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener); // cold
                long without = Long.MAX_VALUE;
                long with = Long.MAX_VALUE;
                for (int round = 0; round < 7; round++) {
                    long t0 = System.nanoTime();
                    VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener);
                    long t1 = System.nanoTime();
                    NativeDigestSidecar.BundledDigest sidecar = NativeDigestSidecar.read(
                            loader::getResourceAsStream, RESOURCE, NativeDigestSidecar.resourceSize(loader, RESOURCE));
                    VesperaNativeLoader.extractCopy(RESOURCE, "demo.dll", base, opener, sidecar);
                    long t2 = System.nanoTime();
                    without = Math.min(without, t1 - t0);
                    with = Math.min(with, t2 - t1);
                }
                System.out.printf("VESPERA_LOADER warm_extract_24MiB no_sidecar_ms=%.1f sidecar_ms=%.1f%n",
                        without / 1e6, with / 1e6);
            }
        } finally {
            deleteTree(dir);
        }
    }

    private static void writeJar(Path jar, Map<String, byte[]> entries) throws IOException {
        try (OutputStream file = Files.newOutputStream(jar); ZipOutputStream zip = new ZipOutputStream(file)) {
            for (Map.Entry<String, byte[]> entry : entries.entrySet()) {
                zip.putNextEntry(new ZipEntry(entry.getKey()));
                zip.write(entry.getValue());
                zip.closeEntry();
            }
        }
    }

    private static void deleteTree(Path root) throws IOException {
        if (!Files.exists(root)) {
            return;
        }
        try (Stream<Path> paths = Files.walk(root)) {
            for (Path path : paths.sorted(Comparator.reverseOrder()).toList()) {
                path.toFile().setWritable(true, true);
                Files.deleteIfExists(path);
            }
        }
    }
}
