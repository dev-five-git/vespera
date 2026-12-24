package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledOnOs;
import org.junit.jupiter.api.condition.OS;

/** Trouble the extraction directory makes, not the library: other programs, its mount options, its name. */
class NativeExtractionTroubleTest {

    private static final byte[] LIBRARY = "a native library".getBytes(StandardCharsets.UTF_8);

    /**
     * A virus scanner or indexer opens a new file the moment it is closed,
     * and not all of them share deletion, so the rename that publishes the
     * library is refused until they are done. That is a delay, not a failure.
     */
    @Test
    @EnabledOnOs(OS.WINDOWS)
    void aScannerHoldingTheNewCopyOnlyDelaysIt() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-scanner-");
        List<Thread> scans = new CopyOnWriteArrayList<>();
        try {
            Path library = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                    () -> new ByteArrayInputStream(LIBRARY) {
                        @Override
                        public void close() {
                            // The first read only hashes the resource; after the second the copy exists.
                            copiesIn(base).forEach(copy -> scans.add(scan(copy)));
                        }
                    });
            assertEquals(1, scans.size(), "the copy was held open while it was published");
            assertArrayEquals(LIBRARY, Files.readAllBytes(library));
            assertEquals(List.of(), copiesIn(base), "nothing is left behind");
        } finally {
            for (Thread scan : scans) {
                scan.join();
            }
            LoaderTestSupport.deleteTree(base);
        }
    }

    private static List<Path> copiesIn(Path base) {
        try (Stream<Path> files = Files.walk(base)) {
            return files.filter(file -> file.toString().endsWith(".tmp")).toList();
        } catch (IOException unreadable) {
            throw new UncheckedIOException(unreadable);
        }
    }

    /** Hold {@code file} open for a while the way {@code java.io} does: readable by all, not to be renamed. */
    private static Thread scan(Path file) {
        try {
            FileInputStream scanner = new FileInputStream(file.toFile());
            Thread scan = new Thread(() -> {
                try (scanner) {
                    Thread.sleep(200);
                } catch (IOException | InterruptedException over) {
                    // Closed either way.
                }
            });
            scan.setDaemon(true);
            scan.start();
            return scan;
        } catch (IOException unreadable) {
            throw new UncheckedIOException(unreadable);
        }
    }

    /** An application started by a thread somebody interrupted still gets its library. */
    @Test
    void anInterruptedThreadExtractsAndReusesTheLibrary() throws Exception {
        Path base = Files.createTempDirectory("vespera-native-interrupted-");
        try {
            for (int start = 0; start < 2; start++) {
                Thread.currentThread().interrupt();
                Path library = VesperaNativeLoader.extract("native/x/demo.dll", "demo.dll", base,
                        () -> new ByteArrayInputStream(LIBRARY));
                assertTrue(Thread.interrupted(), "whoever interrupted it is still heard");
                assertArrayEquals(LIBRARY, Files.readAllBytes(library));
            }
        } finally {
            Thread.interrupted();
            LoaderTestSupport.deleteTree(base);
        }
    }

    /** Hardened hosts mount {@code /tmp} noexec, where the default extraction directory is. */
    @Test
    void aNoexecMountIsNamedAsTheCause() {
        String path = "/tmp/vespera-me/vespera-native-0123456789abcdef/libdemo.so";
        for (String linker : new String[] {
                ": failed to map segment from shared object: Operation not permitted", // glibc
                ": failed to map segment from shared object",
                ": Error loading shared library " + "/tmp/x: Operation not permitted"}) { // musl
            UnsatisfiedLinkError refused = new UnsatisfiedLinkError(path + ": " + path + linker);
            assertGuided(refused, VesperaNativeLoader.withDirectoryGuidance(refused, path, "UTF-8"), "noexec");
        }
        UnsatisfiedLinkError broken = new UnsatisfiedLinkError(path + ": undefined symbol: demo");
        assertSame(broken, VesperaNativeLoader.withDirectoryGuidance(broken, path, "UTF-8"));
    }

    /**
     * The JVM hands Windows the path in the ANSI code page. A character it
     * lacks becomes {@code ?}, Windows looks for another file, and the JVM
     * reports missing dependent libraries for one that is fine.
     */
    @Test
    void aPathTheCodePageCannotExpressIsNamedAsTheCause() {
        String path = "C:\\Users\\\u5f20\\AppData\\Local\\Temp\\vespera-x\\demo.dll";
        UnsatisfiedLinkError mangled = new UnsatisfiedLinkError(
                path.replace('\u5f20', '?') + ": Can't find dependent libraries");
        assertGuided(mangled, VesperaNativeLoader.withDirectoryGuidance(mangled, path, "windows-1252"),
                path, "windows-1252");

        // Any other failure stays what it is: a path the code page has, a JVM that passed the path intact.
        assertSame(mangled, VesperaNativeLoader.withDirectoryGuidance(mangled, "C:\\Temp\\demo.dll", "windows-1252"));
        assertSame(mangled, VesperaNativeLoader.withDirectoryGuidance(mangled, path, "UTF-8"));
        assertSame(mangled, VesperaNativeLoader.withDirectoryGuidance(mangled, path, null));
        assertSame(mangled, VesperaNativeLoader.withDirectoryGuidance(mangled, path, "no such encoding"));
        UnsatisfiedLinkError intact = new UnsatisfiedLinkError(path + ": Can't find dependent libraries");
        assertSame(intact, VesperaNativeLoader.withDirectoryGuidance(intact, path, "windows-1252"));
        UnsatisfiedLinkError silent = new UnsatisfiedLinkError();
        assertSame(silent, VesperaNativeLoader.withDirectoryGuidance(silent, path, "windows-1252"));
    }

    private static void assertGuided(UnsatisfiedLinkError failure, UnsatisfiedLinkError guided, String... named) {
        String message = guided.getMessage();
        assertTrue(message.startsWith(failure.getMessage()), message);
        assertSame(failure, guided.getCause());
        for (String part : named) {
            assertTrue(message.contains(part), message);
        }
        assertTrue(message.contains("-Dvespera.native.dir") && message.contains("VESPERA_NATIVE_DIR"), message);
    }
}
