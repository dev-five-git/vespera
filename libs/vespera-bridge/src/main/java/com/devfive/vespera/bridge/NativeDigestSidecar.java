package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.net.JarURLConnection;
import java.net.URISyntaxException;
import java.net.URL;
import java.net.URLConnection;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HexFormat;
import java.util.function.Function;

/**
 * The digest sidecar the Gradle plugin bundles next to each native library
 * ({@code native/<platform>/<lib>.sha256}): the library's SHA-256, so a warm
 * {@link VesperaBridge#init(String)} can verify the cached extraction against
 * it instead of inflating and hashing the bundled resource first (see
 * {@link VesperaNativeLoader#extractCopy(String, String, java.nio.file.Path,
 * VesperaNativeLoader.ResourceOpener, BundledDigest)}).
 *
 * <p>Trust is unchanged: the sidecar comes from the same JAR as the library,
 * so whoever can change one can change the other, and the extracted copy is
 * still hashed before it is loaded. A JAR without a sidecar (an older plugin,
 * per-platform native jars, a hand-packed JAR) keeps the resource-hashing path.
 */
final class NativeDigestSidecar {

    /** Suffix of the sidecar resource: {@code <lib>.sha256}. */
    static final String SIDECAR_SUFFIX = ".sha256";

    private NativeDigestSidecar() {
    }

    /** A bundled library's digest from its sidecar, and its size ({@code -1} when unknown). */
    record BundledDigest(byte[] sha256, long size) {}

    /**
     * The digest sidecar of {@code resourcePath}, or {@code null} when there is
     * none or it does not start with a SHA-256 in hex: 64 hex digits, then the
     * end, whitespace or (in {@code sha256sum} format) the file name, which is
     * ignored. Without one the resource is hashed, as before sidecars existed.
     * {@code size} is the resource's size as the class loader reports it
     * without reading it (a JAR entry's recorded size; {@code -1} when
     * unknown); it is checked against the cached and the extracted copy.
     *
     * @param open opens a classpath resource, {@code null} when absent
     */
    static BundledDigest read(Function<String, InputStream> open, String resourcePath, long size) {
        InputStream in = open.apply(resourcePath + SIDECAR_SUFFIX);
        if (in == null) {
            return null;
        }
        try (in) {
            byte[] head = in.readNBytes(256);
            int start = 0;
            if (head.length >= 3 && head[0] == (byte) 0xEF && head[1] == (byte) 0xBB && head[2] == (byte) 0xBF) {
                start = 3; // UTF-8 BOM
            }
            while (start < head.length && isAsciiSpace(head[start])) {
                start++;
            }
            int end = start;
            while (end < head.length && isAsciiHex(head[end])) {
                end++;
            }
            if (end - start != 64 || (end < head.length && !isAsciiSpace(head[end]))) {
                return null;
            }
            return new BundledDigest(
                    HexFormat.of().parseHex(new String(head, start, 64, StandardCharsets.US_ASCII)), size);
        } catch (IOException | RuntimeException unreadable) {
            return null;
        }
    }

    private static boolean isAsciiSpace(byte b) {
        return b == ' ' || b == '\t' || b == '\r' || b == '\n';
    }

    private static boolean isAsciiHex(byte b) {
        return (b >= '0' && b <= '9') || (b >= 'a' && b <= 'f') || (b >= 'A' && b <= 'F');
    }

    /**
     * Size of a classpath resource from its metadata, without opening it: a
     * JAR entry's recorded size (also Spring Boot's nested-jar connection, a
     * {@link JarURLConnection}) or a file's length; {@code -1} for any other
     * URL ({@code FileURLConnection} would open the file to answer).
     */
    static long resourceSize(ClassLoader loader, String resourcePath) {
        try {
            URL url = loader.getResource(resourcePath);
            if (url == null) {
                return -1;
            }
            if ("file".equals(url.getProtocol())) {
                return Files.size(Path.of(url.toURI()));
            }
            URLConnection connection = url.openConnection();
            return connection instanceof JarURLConnection jar ? jar.getContentLengthLong() : -1;
        } catch (IOException | URISyntaxException | RuntimeException unknown) {
            return -1;
        }
    }
}
