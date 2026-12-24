package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.net.JarURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.HexFormat;
import java.util.StringTokenizer;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;

/**
 * The digest sidecar the Gradle plugin bundles next to each native library
 * ({@code native/<platform>/<lib>.sha256}): the library's SHA-256, so a warm
 * {@link VesperaBridge#init(String)} can verify the cached extraction against
 * it instead of inflating and hashing the bundled resource first (see
 * {@link VesperaNativeLoader#extractCopy(String, String, java.nio.file.Path,
 * VesperaNativeLoader.ResourceOpener, BundledDigest)}).
 *
 * <p><strong>Format.</strong> Line one is {@code sha256sum} output: 64 hex
 * digits, two spaces, the file name. The plugin adds a comment line (ignored
 * by {@code sha256sum -c}) {@code # vespera-native size=<bytes> crc32=<8 hex>}:
 * the library's size and CRC-32 when the sidecar was written. A sidecar
 * without that line (older plugins, a hand-written one) is still read.
 *
 * <p><strong>A stale sidecar is never trusted.</strong> Code signing,
 * {@code strip} or a shading step may rewrite the library after the sidecar
 * was written. The JAR itself records the size and CRC-32 of the entry it
 * really holds, readable without inflating it, so the sidecar is read from the
 * JAR the library was found in ({@link #read(URL, String)}) and:
 * <ul>
 *   <li>without that entry metadata (a directory on the classpath, an unusual
 *       URL) no sidecar is used: the resource is hashed, which there is
 *       one sequential read of a plain file;</li>
 *   <li>a sidecar whose recorded size / CRC-32 differ from the entry's is
 *       stale: a WARNING is logged and the resource is hashed;</li>
 *   <li>a sidecar without the comment line is used, and the loader checks the
 *       CRC-32 of the cached (or freshly extracted) copy against the entry's
 *       while it hashes it, falling back the same way on a mismatch.</li>
 * </ul>
 * Trust is otherwise unchanged: the sidecar comes from the same JAR as the
 * library, so whoever can change one can change the other, and the extracted
 * copy is still hashed before it is loaded. A JAR without a sidecar keeps the
 * resource-hashing path.
 */
final class NativeDigestSidecar {

    /** Suffix of the sidecar resource: {@code <lib>.sha256}. */
    static final String SIDECAR_SUFFIX = ".sha256";

    /** Start of the comment line carrying the cross-check data. */
    static final String META_PREFIX = "# vespera-native ";

    private NativeDigestSidecar() {
    }

    /**
     * A bundled library's digest from its sidecar, with the size and CRC-32
     * the JAR records for the library entry (never the sidecar's own claims;
     * {@code -1} when unknown, which only tests construct).
     */
    record BundledDigest(byte[] sha256, long size, long crc) {
        BundledDigest(byte[] sha256, long size) {
            this(sha256, size, -1);
        }
    }

    /** A sidecar as written: the digest and the recorded size / CRC-32 ({@code -1} when absent). */
    record Parsed(byte[] sha256, long size, long crc) {}

    /**
     * The digest sidecar next to {@code library}, the bundled resource
     * {@code resourcePath}, when it can be trusted, else {@code null} (hash the
     * resource): no sidecar in the JAR that holds the library, a malformed one,
     * a library outside a JAR, or a sidecar that contradicts the JAR (stale,
     * logged). One connection to that JAR answers it all, also Spring Boot's to
     * a nested one: asking the class loader for the sidecar would search the
     * classpath again, and could find that of another JAR's library.
     */
    static BundledDigest read(URL library, String resourcePath) {
        try {
            // The JDK's own connection hands out a JarFile of ours when asked not to cache.
            return library != null && library.openConnection() instanceof JarURLConnection jar
                    ? read(jar, jar.getClass().getModule() == Object.class.getModule(), resourcePath) : null;
        } catch (IOException | RuntimeException unknown) {
            return null;
        }
    }

    /**
     * {@link #read(URL, String)} for a connection to the library entry that is
     * not yet connected.
     *
     * <p>{@code privateJarFile}: the connection is the JDK's. By default it
     * would take its {@link JarFile} from a JVM-wide cache that the class
     * loader's own handle is not part of, leaving a second handle on the
     * application JAR open for the life of the JVM (on Windows that also keeps
     * the file from being replaced). So it is switched to
     * {@code useCaches(false)}, which makes the {@link JarFile} this call's
     * own, and that is closed again. Any other connection (Spring Boot's
     * nested-jar loader) is left as it is: its {@link JarFile} may be the very
     * instance the application's class loader reads from, which must never be
     * closed here.
     */
    static BundledDigest read(JarURLConnection connection, boolean privateJarFile, String resourcePath)
            throws IOException {
        if (privateJarFile) {
            connection.setUseCaches(false);
        }
        JarFile file = connection.getJarFile();
        try {
            JarEntry library = connection.getJarEntry();
            JarEntry sidecar = library == null
                    ? null : file.getJarEntry(connection.getEntryName().concat(SIDECAR_SUFFIX));
            return sidecar == null ? null
                    : trusted(parse(file.getInputStream(sidecar)), resourcePath, library.getSize(), library.getCrc());
        } finally {
            if (privateJarFile && !connection.getUseCaches()) {
                file.close();
            }
        }
    }

    /**
     * {@code sidecar} when it can be trusted for a library entry of {@code size}
     * bytes and CRC-32 {@code crc} ({@code -1}: the JAR does not say), else
     * {@code null}.
     */
    static BundledDigest trusted(Parsed sidecar, String resourcePath, long size, long crc) {
        if (sidecar == null || size < 0 || crc < 0) {
            return null;
        }
        if ((sidecar.size() >= 0 && sidecar.size() != size) || (sidecar.crc() >= 0 && sidecar.crc() != crc)) {
            warnStale(resourcePath, "it records size=" + sidecar.size() + " crc32=" + crcHex(sidecar.crc())
                    + " but the bundled library has size=" + size + " crc32=" + crcHex(crc));
            return null;
        }
        return new BundledDigest(sidecar.sha256(), size, crc);
    }

    /** One WARNING for a sidecar that does not describe the bundled library. */
    static void warnStale(String resourcePath, String why) {
        BridgeLog.LOG.log(System.Logger.Level.WARNING, "vespera: ignoring the stale digest sidecar " + resourcePath
                + SIDECAR_SUFFIX + " (" + why + "): the library was changed after the sidecar was written"
                + " (code signing, strip, a repackaged JAR). Hashing the bundled library instead;"
                + " regenerate the sidecar after the last step that rewrites the library to keep"
                + " the fast warm start.");
    }

    static String crcHex(long crc) {
        return crc < 0 ? "?" : String.format("%08x", crc);
    }

    /**
     * The sidecar {@code in} as written, or {@code null} when
     * it does not start with a SHA-256 in hex: 64 hex digits,
     * then the end, whitespace or (in {@code sha256sum} format) the file name,
     * which is ignored. A malformed {@value #META_PREFIX} line is ignored (the
     * sidecar then counts as one without cross-check data).
     */
    static Parsed parse(InputStream in) {
        try (in) {
            byte[] head = in.readNBytes(2048);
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
            byte[] sha256 = HexFormat.of().parseHex(new String(head, start, 64, StandardCharsets.US_ASCII));
            long[] meta = parseMeta(new String(head, end, head.length - end, StandardCharsets.ISO_8859_1));
            return new Parsed(sha256, meta[0], meta[1]);
        } catch (IOException | RuntimeException unreadable) {
            return null;
        }
    }

    /** {@code {size, crc32}} of the first {@value #META_PREFIX} line of {@code rest}; {@code -1}s without a valid one. */
    private static long[] parseMeta(String rest) {
        long[] none = {-1, -1};
        for (StringTokenizer lines = new StringTokenizer(rest, "\r\n"); lines.hasMoreTokens(); ) {
            String line = lines.nextToken();
            if (!line.startsWith(META_PREFIX)) {
                continue;
            }
            long size = -1;
            long crc = -1;
            try {
                StringTokenizer tokens = new StringTokenizer(line.substring(META_PREFIX.length()).trim(), " \t");
                while (tokens.hasMoreTokens()) {
                    String token = tokens.nextToken();
                    if (token.startsWith("size=")) {
                        size = Long.parseLong(token.substring(5));
                    } else if (token.startsWith("crc32=")) {
                        crc = Long.parseLong(token.substring(6), 16);
                    }
                }
            } catch (NumberFormatException malformed) {
                return none;
            }
            return size < 0 || crc < 0 || crc > 0xFFFF_FFFFL ? none : new long[] {size, crc};
        }
        return none;
    }

    private static boolean isAsciiSpace(byte b) {
        return b == ' ' || b == '\t' || b == '\r' || b == '\n';
    }

    private static boolean isAsciiHex(byte b) {
        return (b >= '0' && b <= '9') || (b >= 'a' && b <= 'f') || (b >= 'A' && b <= 'F');
    }

    /** A resource that is there, and the URL it was found at ({@code null}: its loader names none). */
    record Located(URL url) {}

    /**
     * Look for the resource {@code path}: {@code null} when {@code loader} has
     * none. A loader that serves the resource without naming a URL for it has
     * it, too.
     */
    static Located locate(ClassLoader loader, String path) {
        URL url = loader.getResource(path);
        if (url != null) {
            return new Located(url);
        }
        try (InputStream in = loader.getResourceAsStream(path)) {
            return in == null ? null : new Located(null);
        } catch (IOException closing) {
            return new Located(null);
        }
    }
}
