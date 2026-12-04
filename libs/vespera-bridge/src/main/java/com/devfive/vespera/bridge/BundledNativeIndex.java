package com.devfive.vespera.bridge;

import java.io.IOException;
import java.net.JarURLConnection;
import java.net.URISyntaxException;
import java.net.URL;
import java.net.URLConnection;
import java.nio.file.DirectoryIteratorException;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Enumeration;
import java.util.List;
import java.util.Map;
import java.util.SortedMap;
import java.util.SortedSet;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;

/**
 * Diagnostics for a missing bundled native library: which
 * {@code native/<platform>/<file>} resources the classpath DOES carry (the
 * app jar, or per-platform native jars such as
 * {@code myapp-native-0.1.0-linux-x86_64.jar}), so the error names the
 * platforms found next to the host platform instead of only the paths tried.
 *
 * <p>Only used on the failure path; every probe is best effort and never
 * throws.
 */
final class BundledNativeIndex {

    /**
     * The JVM {@code os.arch} values the bridge loader looks up; the same set
     * the Gradle plugin accepts for {@code targets} keys (the plugin's private
     * {@code NativePlatform} allowlist, not importable from here). The two lists
     * are kept in step by hand: {@code BundledNativeIndexTest}'s probe-coverage
     * test spells out a copy of the plugin's list and checks every entry here
     * is probed.
     */
    private static final List<String> LOADER_ARCHES = List.of(
            "x86_64", "aarch64", "x86", "arm", "riscv64", "ppc64le", "ppc64", "s390x",
            "loongarch64", "sparc", "sparcv9", "mips64el", "mips64", "mipsel", "mips");

    /**
     * Platforms probed by exact resource name, for jars built without
     * directory entries (which {@link ClassLoader#getResources} cannot list):
     * every {@code <os>-<arch>} the plugin accepts ({@code linux}, {@code macos},
     * {@code windows} times {@link #LOADER_ARCHES}) plus the {@code -musl}
     * Linux variants.
     */
    static final List<String> KNOWN_PLATFORMS = knownPlatforms();

    private static List<String> knownPlatforms() {
        List<String> platforms = new ArrayList<>();
        for (String arch : LOADER_ARCHES) {
            platforms.add("linux-" + arch);
            platforms.add("linux-" + arch + "-musl");
            platforms.add("macos-" + arch);
            platforms.add("windows-" + arch);
        }
        return List.copyOf(platforms);
    }

    private BundledNativeIndex() {}

    /** {@code platform -> library file names} of every {@code native/<platform>/<file>} found. */
    static SortedMap<String, SortedSet<String>> scan(ClassLoader loader, String filename) {
        SortedMap<String, SortedSet<String>> found = new TreeMap<>();
        if (loader == null) {
            return found;
        }
        try {
            Enumeration<URL> roots = loader.getResources("native/");
            while (roots.hasMoreElements()) {
                list(roots.nextElement(), found);
            }
        } catch (IOException | RuntimeException unlistable) {
            // Best effort: fall back to the known-platform probes below.
        }
        for (String platform : KNOWN_PLATFORMS) {
            try {
                if (loader.getResource("native/" + platform + "/" + filename) != null) {
                    add(found, platform, filename);
                }
            } catch (RuntimeException ignored) {
                // Best effort.
            }
        }
        return found;
    }

    private static void list(URL root, Map<String, SortedSet<String>> found) {
        try {
            if ("file".equals(root.getProtocol())) {
                listDirectory(Paths.get(root.toURI()), found);
                return;
            }
            URLConnection connection = root.openConnection();
            if (connection instanceof JarURLConnection jarConnection) {
                // useCaches=false makes getJarFile() a fresh JarFile we own and
                // may close: the JDK jar: handler and Spring Boot's 3.2+ loader
                // (UrlJarFiles.getOrCreate(false, ..)) open a new one; the
                // CLASSIC loader hands out a JarFileWrapper whose own ZipFile is
                // closed at construction (close is a no-op, the parent stays open).
                jarConnection.setUseCaches(false);
                try (JarFile jar = jarConnection.getJarFile()) {
                    Enumeration<JarEntry> entries = jar.entries();
                    while (entries.hasMoreElements()) {
                        addEntry(entries.nextElement().getName(), found);
                    }
                }
            }
        } catch (IOException | URISyntaxException | RuntimeException unlistable) {
            // Best effort: an unreadable root is skipped.
        }
    }

    private static void listDirectory(Path nativeDir, Map<String, SortedSet<String>> found)
            throws IOException {
        listDirectory(nativeDir, found,
                platform -> Files.newDirectoryStream(platform, Files::isRegularFile));
    }

    /** Opens the file listing of one {@code native/<platform>} directory. */
    @FunctionalInterface
    interface PlatformFiles {
        DirectoryStream<Path> open(Path platform) throws IOException;
    }

    /**
     * Lists every platform folder; one unreadable folder is skipped on its own,
     * so the folders after it still reach the diagnostic.
     */
    static void listDirectory(
            Path nativeDir, Map<String, SortedSet<String>> found, PlatformFiles files)
            throws IOException {
        try (DirectoryStream<Path> platforms = Files.newDirectoryStream(nativeDir, Files::isDirectory)) {
            for (Path platform : platforms) {
                try (DirectoryStream<Path> entries = files.open(platform)) {
                    for (Path file : entries) {
                        add(found, platform.getFileName().toString(), file.getFileName().toString());
                    }
                } catch (IOException | DirectoryIteratorException | SecurityException unreadable) {
                    // Best effort: this platform is skipped, the others still count.
                }
            }
        }
    }

    /** Record a jar entry named exactly {@code native/<platform>/<file>}. */
    static void addEntry(String name, Map<String, SortedSet<String>> found) {
        if (!name.startsWith("native/")) {
            return;
        }
        String[] parts = name.substring("native/".length()).split("/", -1);
        if (parts.length == 2 && !parts[0].isEmpty() && !parts[1].isEmpty()) {
            add(found, parts[0], parts[1]);
        }
    }

    private static void add(Map<String, SortedSet<String>> found, String platform, String file) {
        found.computeIfAbsent(platform, p -> new TreeSet<>()).add(file);
    }

    /**
     * The explanation appended to "Not found in JAR: ...": the platforms that
     * bundle {@code filename}, or every native library found when none does.
     */
    static String describe(String hostPlatform, String filename, Map<String, SortedSet<String>> found) {
        List<String> withLibrary = new ArrayList<>();
        List<String> others = new ArrayList<>();
        found.forEach((platform, files) -> {
            if (files.contains(filename)) {
                withLibrary.add(platform);
            }
            for (String file : files) {
                if (!file.equals(filename)) {
                    others.add("native/" + platform + "/" + file);
                }
            }
        });
        String fix = " Add the native jar for " + hostPlatform + " to the runtime classpath"
                + " (e.g. runtimeOnly(\"<group>:<artifact>:<version>:" + hostPlatform + "\"),"
                + " published by the Gradle plugin's vespera.nativeJarPlatforms) or bundle that"
                + " build into the application jar.";
        if (!withLibrary.isEmpty()) {
            return ". Host platform is " + hostPlatform + "; the classpath bundles " + filename
                    + " only for " + withLibrary + "." + fix;
        }
        if (!others.isEmpty()) {
            return ". Host platform is " + hostPlatform + "; no platform bundles " + filename
                    + ", but the classpath has " + others
                    + " (does the VesperaBridge.init library name match the cdylib?).";
        }
        return ". Host platform is " + hostPlatform + "; the classpath bundles no native/<platform>/"
                + " library at all." + fix;
    }
}
