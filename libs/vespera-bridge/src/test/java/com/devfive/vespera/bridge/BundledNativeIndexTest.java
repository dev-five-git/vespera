package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.MalformedURLException;
import java.net.URI;
import java.net.URISyntaxException;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.AccessDeniedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Collections;
import java.util.Enumeration;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.SortedMap;
import java.util.SortedSet;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.jar.JarEntry;
import java.util.jar.JarOutputStream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Per-platform native jars on the classpath: lookup + "which platforms are there" diagnostics. */
class BundledNativeIndexTest {

    @TempDir
    Path tmp;

    /** A classifier jar like {@code myapp-native-0.1.0-<platform>.jar}. */
    private Path nativeJar(String platform, String file, boolean directoryEntries) throws IOException {
        Path jar = tmp.resolve("myapp-native-0.1.0-" + platform + ".jar");
        try (OutputStream out = Files.newOutputStream(jar); JarOutputStream zip = new JarOutputStream(out)) {
            if (directoryEntries) {
                zip.putNextEntry(new JarEntry("native/"));
                zip.closeEntry();
                zip.putNextEntry(new JarEntry("native/" + platform + "/"));
                zip.closeEntry();
            }
            zip.putNextEntry(new JarEntry("native/" + platform + "/" + file));
            zip.write(("lib for " + platform).getBytes(StandardCharsets.UTF_8));
            zip.closeEntry();
            zip.putNextEntry(new JarEntry("META-INF/vespera.txt"));
            zip.closeEntry();
        }
        return jar;
    }

    private URLClassLoader classpath(Path... roots) throws IOException {
        URL[] urls = new URL[roots.length];
        for (int i = 0; i < roots.length; i++) {
            urls[i] = roots[i].toUri().toURL();
        }
        return new URLClassLoader(urls, null);
    }

    @Test
    void scanListsEveryClassifierJarDirectoryAndUnlistableJar() throws IOException {
        Path dir = tmp.resolve("classes");
        Files.createDirectories(dir.resolve("native/linux-aarch64"));
        Files.writeString(dir.resolve("native/linux-aarch64/libdemo.so"), "dir");
        Files.writeString(dir.resolve("native/README.txt"), "not a platform folder");
        // A classpath entry that cannot be opened as a jar: the scan skips it and keeps the rest.
        Path unlistable = Files.writeString(tmp.resolve("corrupt-native.jar"), "not a zip archive");
        try (URLClassLoader loader = classpath(
                unlistable,
                nativeJar("linux-x86_64", "libdemo.so", true),
                nativeJar("windows-x86_64", "other.dll", true),
                // No directory entries: invisible to getResources("native/"),
                // found by the known-platform probe instead.
                nativeJar("macos-aarch64", "libdemo.dylib", false),
                dir)) {
            SortedMap<String, SortedSet<String>> found = BundledNativeIndex.scan(loader, "libdemo.dylib");

            assertEquals(new TreeMap<>(Map.of(
                    "linux-aarch64", new TreeSet<>(List.of("libdemo.so")),
                    "linux-x86_64", new TreeSet<>(List.of("libdemo.so")),
                    "macos-aarch64", new TreeSet<>(List.of("libdemo.dylib")),
                    "windows-x86_64", new TreeSet<>(List.of("other.dll")))), found);
        }
        assertTrue(BundledNativeIndex.scan(null, "x").isEmpty());
    }

    /**
     * One unreadable platform folder must not hide the folders listed after it:
     * the seam fails the first folder it is asked for, the second one still counts.
     */
    @Test
    void anUnreadablePlatformFolderDoesNotHideTheOthers() throws IOException {
        Path nativeDir = tmp.resolve("native-root");
        Files.createDirectories(nativeDir.resolve("linux-x86_64"));
        Files.writeString(nativeDir.resolve("linux-x86_64/libdemo.so"), "a");
        Files.createDirectories(nativeDir.resolve("windows-x86_64"));
        Files.writeString(nativeDir.resolve("windows-x86_64/other.dll"), "b");
        AtomicBoolean failedOnce = new AtomicBoolean();
        SortedMap<String, SortedSet<String>> found = new TreeMap<>();
        BundledNativeIndex.listDirectory(nativeDir, found, platform -> {
            if (failedOnce.compareAndSet(false, true)) {
                throw new AccessDeniedException(platform.toString());
            }
            return Files.newDirectoryStream(platform, Files::isRegularFile);
        });
        assertEquals(1, found.size(), "the folder after the unreadable one is still listed");
    }

    @Test
    void scanSurvivesAFailingClassLoader() {
        ClassLoader broken = new ClassLoader(null) {
            @Override
            public Enumeration<URL> getResources(String name) throws IOException {
                throw new IOException("boom");
            }

            @Override
            public URL getResource(String name) {
                throw new IllegalStateException("boom");
            }
        };
        assertTrue(BundledNativeIndex.scan(broken, "libdemo.so").isEmpty());
    }

    /**
     * A jar without directory entries is seen only through the exact-name probes, so every
     * platform the Gradle plugin accepts must be probed, not just the common ones.
     */
    @Test
    void knownPlatformProbesCoverEveryArchTheGradlePluginAccepts() {
        // The arches the Gradle plugin accepts (NativePlatform.LOADER_ARCHES), spelled out
        // here rather than read from the production list, so dropping one fails this test.
        List<String> arches = List.of(
                "x86_64", "aarch64", "x86", "arm", "riscv64", "ppc64le", "ppc64", "s390x",
                "loongarch64", "sparc", "sparcv9", "mips64el", "mips64", "mipsel", "mips");
        Set<String> expected = new TreeSet<>();
        for (String arch : arches) {
            expected.add("linux-" + arch);
            expected.add("linux-" + arch + "-musl");
            expected.add("macos-" + arch);
            expected.add("windows-" + arch);
        }
        Set<String> served = new TreeSet<>();
        for (String platform : expected) {
            served.add("native/" + platform + "/libdemo.so");
        }
        ClassLoader probesOnly = new ClassLoader(null) {
            @Override
            public Enumeration<URL> getResources(String name) {
                return Collections.emptyEnumeration();
            }

            @Override
            public URL getResource(String name) {
                return served.contains(name) ? fileUrl(name) : null;
            }
        };
        assertEquals(List.copyOf(expected),
                List.copyOf(BundledNativeIndex.scan(probesOnly, "libdemo.so").keySet()));
    }

    private static URL fileUrl(String resource) {
        try {
            return new URI("file", null, "/" + resource, null).toURL();
        } catch (URISyntaxException | MalformedURLException e) {
            throw new IllegalStateException(e);
        }
    }

    @Test
    void classifierJarOnTheClasspathResolvesForItsPlatformOnly() throws IOException {
        try (URLClassLoader loader = classpath(
                nativeJar("linux-x86_64", "libdemo.so", true),
                nativeJar("linux-aarch64-musl", "libdemo.so", true))) {
            VesperaNativeLoader.BundledResource<InputStream> musl = VesperaNativeLoader.resolveBundledResource(
                    List.of("linux-aarch64-musl", "linux-aarch64"), "libdemo.so", loader::getResourceAsStream);
            try (InputStream in = musl.found()) {
                assertEquals("native/linux-aarch64-musl/libdemo.so", musl.path());
                assertEquals("lib for linux-aarch64-musl", new String(in.readAllBytes(), StandardCharsets.UTF_8));
            }
            assertThrows(VesperaNativeLoader.BundledNativeAbsent.class,
                    () -> VesperaNativeLoader.resolveBundledResource(
                            List.of("macos-aarch64"), "libdemo.dylib", loader::getResourceAsStream));
        }
    }

    @Test
    void addEntryKeepsOnlyNativePlatformFiles() {
        SortedMap<String, SortedSet<String>> found = new TreeMap<>();
        for (String name : List.of("native/linux-x86_64/libdemo.so", "native/", "native/linux-x86_64/",
                "native/x.so", "native/a/b/c.so", "other/linux-x86_64/libdemo.so", "native//x.so")) {
            BundledNativeIndex.addEntry(name, found);
        }
        assertEquals(new TreeMap<>(Map.of("linux-x86_64", new TreeSet<>(List.of("libdemo.so")))), found);
    }

    @Test
    void describeNamesThePlatformsFoundNextToTheHost() {
        Map<String, SortedSet<String>> found = new TreeMap<>(Map.of(
                "macos-aarch64", new TreeSet<>(List.of("libdemo.so")),
                "windows-x86_64", new TreeSet<>(List.of("libdemo.so"))));

        String other = BundledNativeIndex.describe("linux-x86_64", "libdemo.so", found);
        assertTrue(other.contains("Host platform is linux-x86_64"), other);
        assertTrue(other.contains("libdemo.so only for [macos-aarch64, windows-x86_64]"), other);
        assertTrue(other.contains("runtimeOnly(\"<group>:<artifact>:<version>:linux-x86_64\")"), other);

        String misnamed = BundledNativeIndex.describe("linux-x86_64", "libwrong.so", found);
        assertTrue(misnamed.contains("no platform bundles libwrong.so"), misnamed);
        assertTrue(misnamed.contains("native/macos-aarch64/libdemo.so"), misnamed);

        String none = BundledNativeIndex.describe("linux-x86_64", "libdemo.so", Map.of());
        assertTrue(none.contains("no native/<platform>/ library at all"), none);
    }

    @Test
    void absentBundledLibraryMessageCarriesTheDiagnostics() {
        VesperaNativeLoader.BundledNativeAbsent error = assertThrows(
                VesperaNativeLoader.BundledNativeAbsent.class,
                () -> VesperaNativeLoader.loadBundled("absent_lib"));
        assertTrue(error.getMessage().startsWith("Not found in JAR: native/"), error.getMessage());
        assertTrue(error.getMessage().contains(". Host platform is "), error.getMessage());
    }

    /** A library found on the system path is loaded without the sixty resource lookups the diagnostics take. */
    @Test
    void theDiagnosticsAreWorkedOutOnlyWhenTheMessageIsRead() {
        int[] scans = {0};
        VesperaNativeLoader.BundledNativeAbsent absent = new VesperaNativeLoader.BundledNativeAbsent(
                "Not found in JAR: native/x/libdemo.so", () -> {
                    scans[0]++;
                    return ". Host platform is x.";
                });
        VesperaNativeLoader.loadNativeLibrary("demo", name -> { throw absent; }, name -> { });
        assertEquals(0, scans[0]);

        String message = assertThrows(UnsatisfiedLinkError.class, () -> VesperaNativeLoader.loadNativeLibrary(
                "demo", name -> { throw absent; }, name -> { throw new UnsatisfiedLinkError("no demo"); }))
                .getMessage();
        assertEquals("Cannot load native library 'demo': Not found in JAR: native/x/libdemo.so. Host platform is x."
                + " System library path fallback: no demo", message);
        assertEquals("Not found in JAR: native/x/libdemo.so. Host platform is x.", absent.getMessage());
        assertEquals(1, scans[0]);
    }

    @Test
    void systemFallbackFailureKeepsBothCauses() {
        VesperaNativeLoader.BundledNativeAbsent absent =
                new VesperaNativeLoader.BundledNativeAbsent("Not found in JAR: native/x/libdemo.so. Host platform is x.");
        UnsatisfiedLinkError notOnPath = new UnsatisfiedLinkError("no demo in java.library.path");

        UnsatisfiedLinkError combined = assertThrows(UnsatisfiedLinkError.class,
                () -> VesperaNativeLoader.loadNativeLibrary("demo",
                        name -> { throw absent; }, name -> { throw notOnPath; }));

        assertTrue(combined.getMessage().startsWith("Cannot load native library 'demo': Not found in JAR"),
                combined.getMessage());
        assertTrue(combined.getMessage().endsWith("System library path fallback: no demo in java.library.path"),
                combined.getMessage());
        assertSame(notOnPath, combined.getCause());
        assertInstanceOf(VesperaNativeLoader.BundledNativeAbsent.class, combined.getSuppressed()[0]);

        // A successful fallback is silent.
        VesperaNativeLoader.loadFromSystemPath("demo", absent, name -> { });
    }
}
