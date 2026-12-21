package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.stream.Stream;
import java.util.zip.CRC32;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;

/** Shared helpers of the native-loader tests. */
final class LoaderTestSupport {

    private LoaderTestSupport() {
    }

    /** A check that may throw. */
    @FunctionalInterface
    interface Action {
        void run() throws Exception;
    }

    /** The WARNING messages {@link VesperaBridge}'s logger emits while {@code action} runs. */
    static List<String> warningsDuring(Action action) throws Exception {
        java.util.logging.Logger jul = java.util.logging.Logger.getLogger(VesperaBridge.class.getName());
        List<String> warnings = new CopyOnWriteArrayList<>();
        java.util.logging.Handler capture = new java.util.logging.Handler() {
            @Override
            public void publish(java.util.logging.LogRecord record) {
                if (record.getLevel() == java.util.logging.Level.WARNING) {
                    warnings.add(record.getMessage());
                }
            }

            @Override
            public void flush() {}

            @Override
            public void close() {}
        };
        jul.addHandler(capture);
        try {
            action.run();
        } finally {
            jul.removeHandler(capture);
        }
        return warnings;
    }

    static byte[] sha256(byte[] bytes) throws Exception {
        return MessageDigest.getInstance("SHA-256").digest(bytes);
    }

    static String sha256Hex(byte[] bytes) throws Exception {
        return HexFormat.of().formatHex(sha256(bytes));
    }

    static long crc32(byte[] bytes) {
        CRC32 crc = new CRC32();
        crc.update(bytes);
        return crc.getValue();
    }

    /** The sidecar text the Gradle plugin writes for {@code library} named {@code name}. */
    static String pluginSidecar(byte[] library, String name) throws Exception {
        return sha256Hex(library) + "  " + name + "\n# vespera-native size=" + library.length
                + " crc32=" + String.format("%08x", crc32(library)) + "\n";
    }

    /** The sidecar text plugins before the cross-check line wrote. */
    static String legacySidecar(byte[] library, String name) throws Exception {
        return sha256Hex(library) + "  " + name + "\n";
    }

    static void writeJar(Path jar, Map<String, byte[]> entries) throws IOException {
        try (OutputStream file = Files.newOutputStream(jar); ZipOutputStream zip = new ZipOutputStream(file)) {
            for (Map.Entry<String, byte[]> entry : entries.entrySet()) {
                zip.putNextEntry(new ZipEntry(entry.getKey()));
                zip.write(entry.getValue());
                zip.closeEntry();
            }
        }
    }

    static void deleteTree(Path root) throws IOException {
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
