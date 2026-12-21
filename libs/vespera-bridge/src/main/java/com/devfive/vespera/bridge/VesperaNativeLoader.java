package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.InputStream;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.InvalidPathException;
import java.nio.file.LinkOption;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardCopyOption;
import java.nio.file.attribute.PosixFilePermission;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.security.DigestInputStream;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;
import java.util.List;
import java.util.Set;
import java.util.function.Function;
import java.util.function.UnaryOperator;
import java.util.zip.CRC32;

/**
 * Native library lookup/extraction helpers for {@link VesperaBridge}.
 *
 * <p><strong>Content-addressed extraction.</strong> The bundled cdylib is
 * extracted to
 * {@code <base>/vespera-native-<sha256-prefix>/<libname>}, where
 * {@code <base>} is the first of: system property {@code vespera.native.dir},
 * environment variable {@code VESPERA_NATIVE_DIR}, or the per-user default
 * {@code <java.io.tmpdir>/vespera-<user.name>} (user name restricted to
 * {@code [A-Za-z0-9._-]}; a name that had to be sanitized gets a SHA-256
 * suffix, see {@link UserDirectoryName}).
 * A JVM restart reuses the existing file when its SHA-256 matches the bundled
 * resource (no new copy per start, nothing to clean up on exit — which
 * {@code deleteOnExit} never managed for a loaded Windows DLL); directories
 * of builds no JVM used for 30 days are removed by {@link NativeCacheSweep}. Point
 * {@code vespera.native.dir} at an exec-permitted directory when
 * {@code /tmp} is mounted {@code noexec}.
 *
 * <p><strong>Private directories (POSIX).</strong> Both the base and the
 * hash directory are created {@code 0700} and then verified — not a
 * symbolic link, owned by the current user, not group/other-writable —
 * before a cached copy is trusted, and every ancestor of the base must be
 * owned by this user or {@code root} and not group/other-writable unless
 * sticky (see {@link NativeExtractionDir#requireSafeAncestors}); the base is resolved to its
 * real path once and the library is extracted, verified and loaded through
 * that path, so the checked chain is the loaded chain and another local user can
 * neither plant nor swap the library between the digest check and
 * {@code System.load}.
 * "The current user" never comes from the directory being verified while
 * a trusted source answers ({@link CurrentUser}).
 * The extracted file is made owner read/execute only ({@code 0500}).  When
 * verification fails (a squatted, shared or symlinked directory) the
 * library is extracted into a fresh private
 * {@code Files.createTempDirectory("vespera-native-fresh-")} for this JVM only,
 * with no reuse, and a warning is logged.  On file systems without POSIX
 * attributes (Windows) the base and the hash directory are checked for their
 * owner and ACL (see {@link NativeExtractionDir#prepareAclDir}); a directory that fails it — or a
 * file system without ACLs — falls back to a fresh, randomly named temp
 * directory. Unlike the POSIX path, the ancestors of the base directory are
 * not checked there: a user who may rename a shared base directory's parent
 * can still swap the directory between the check and {@code System.load}.
 * Point {@code -Dvespera.native.dir} only at a location in a
 * directory this user alone can modify (the default temp location is).
 *
 * <p>A fresh extraction writes a temp file inside the target directory and
 * publishes it with an atomic rename, so concurrent JVMs either see no file
 * or a complete one; a JVM that loses the rename race verifies and reuses
 * the winner's file.
 */
final class VesperaNativeLoader {

    private static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());

    private static final Set<PosixFilePermission> OWNER_READ_EXEC_FILE =
            PosixFilePermissions.fromString("r-x------");

    private VesperaNativeLoader() {}

    /** Loading seam: {@code loadBundled} / {@code System::loadLibrary} in production, fakes in tests. */
    @FunctionalInterface
    interface NativeLibraryLoader {
        void load(String libraryName);
    }

    /**
     * Load {@code libraryName} for {@link VesperaBridge#init(String)}: the
     * bundled (JAR-embedded) copy first, the system library path when none is
     * bundled; a link failure is rewrapped with deployment guidance.
     */
    static void loadNativeLibrary(
            String libraryName,
            NativeLibraryLoader bundledLoader,
            NativeLibraryLoader systemLoader) {
        try {
            try {
                bundledLoader.load(libraryName);
            } catch (BundledNativeAbsent absent) {
                loadFromSystemPath(libraryName, absent, systemLoader);
            }
        } catch (UnsatisfiedLinkError failure) {
            throw withDeploymentGuidance(failure, libraryName);
        }
    }

    /** System property selecting the extraction base directory. */
    static final String NATIVE_DIR_PROPERTY = "vespera.native.dir";
    /** Environment variable selecting the extraction base directory. */
    static final String NATIVE_DIR_ENV = "VESPERA_NATIVE_DIR";
    /** Number of hex digits of the SHA-256 used in the directory name. */
    static final int DIGEST_PREFIX_HEX = 16;
    /**
     * Legacy files, and fresh per-JVM directories ({@link NativeExtractionSweep}), younger than
     * this may still be mid-load by an old JVM and are not swept.
     */
    static final long LEGACY_MIN_AGE_MILLIS = 60L * 60L * 1000L;

    /**
     * Signals the bundled native library is genuinely ABSENT from the
     * classpath — the one legitimate reason to fall back to the system
     * library path.
     */
    static final class BundledNativeAbsent extends RuntimeException {
        BundledNativeAbsent(String message) {
            super(message);
        }
    }

    @FunctionalInterface
    interface TempFileDeleter {
        void delete(Path path) throws IOException;
    }

    /** Supplies the bundled resource stream (re-openable: read up to twice). */
    @FunctionalInterface
    interface ResourceOpener {
        InputStream open() throws IOException;
    }

    /** The bundled resource chosen by {@link #resolveBundledResource}, already opened. */
    record BundledResource(String path, InputStream stream) {}

    static void loadBundled(String libraryName) {
        String os = detectOs();
        String filename = mapLibraryName(os, libraryName);
        ClassLoader loader = VesperaBridge.class.getClassLoader();
        List<String> platforms = NativePlatformDetector.hostCandidatePlatforms(NativePlatformDetector.HOST);
        BundledResource found;
        try {
            found = resolveBundledResource(platforms, filename, loader::getResourceAsStream);
        } catch (BundledNativeAbsent absent) {
            throw new BundledNativeAbsent(absent.getMessage() + BundledNativeIndex.describe(
                    platforms.get(0), filename, BundledNativeIndex.scan(loader, filename)));
        }
        String resourcePath = found.path();
        InputStream[] first = {found.stream()};
        ResourceOpener opener = () -> {
            InputStream in = first[0];
            first[0] = null;
            if (in == null) {
                in = loader.getResourceAsStream(resourcePath);
            }
            if (in == null) {
                throw new IOException("bundled resource disappeared: " + resourcePath);
            }
            return in;
        };
        Extracted extracted;
        try {
            // Inside the try: an invalid directory must still close the
            // bundled resource stream opened above.
            Path baseDir = resolveExtractionBaseDir(System::getProperty, System::getenv);
            // A bundled digest sidecar spares a warm start the inflate + hash of the resource.
            NativeDigestSidecar.BundledDigest sidecar = NativeDigestSidecar.read(
                    loader::getResourceAsStream, resourcePath,
                    NativeDigestSidecar.entryOf(loader, resourcePath));
            try {
                // Claimed before the load: no sweep of unused cache directories removes it.
                extracted = NativeCacheSweep.extractAndClaim(
                        () -> extractCopy(resourcePath, filename, baseDir, opener, sidecar),
                        System.currentTimeMillis());
            } catch (IOException e) {
                UnsatisfiedLinkError ule = new UnsatisfiedLinkError("Extract failed: " + e.getMessage()
                        + " (extraction dir " + baseDir + "; override with -D" + NATIVE_DIR_PROPERTY
                        + " or " + NATIVE_DIR_ENV + ")");
                ule.initCause(e);
                throw ule;
            }
        } finally {
            closeQuietly(first[0]);
        }
        Extracted loaded = extracted;
        try {
            loadExtracted(loaded, System::load, Files::deleteIfExists);
        } catch (UnsatisfiedLinkError notLoaded) {
            NativeCacheSweep.release(loaded.library().getParent()); // not in use by this JVM after all
            throw notLoaded;
        }
        // Off the start-up path: the library is loaded, cleanup is best effort.
        NativeExtractionSweep.startBackground(() -> NativeExtractionSweep.cleanupAfterLoad(
                System.getProperty("java.io.tmpdir"), loaded, System.currentTimeMillis()));
    }

    /**
     * {@link #resolveBaseDir}, with a path the file system rejects (literal
     * quotes from a Windows shell: {@code -Dvespera.native.dir="C:\native"})
     * turned into the usual {@link UnsatisfiedLinkError} naming the settings
     * to fix instead of a raw {@link InvalidPathException}.
     */
    static Path resolveExtractionBaseDir(UnaryOperator<String> properties, UnaryOperator<String> env) {
        try {
            return resolveBaseDir(properties, env);
        } catch (InvalidPathException invalid) {
            UnsatisfiedLinkError ule = new UnsatisfiedLinkError("Invalid native extraction directory: "
                    + invalid.getMessage() + " (set -D" + NATIVE_DIR_PROPERTY + " or " + NATIVE_DIR_ENV
                    + " to a valid directory path, or fix java.io.tmpdir)");
            ule.initCause(invalid);
            throw ule;
        }
    }

    /**
     * {@code System.load} the verified extracted copy. A private copy that
     * cannot be loaded here is deleted with its temp directory: its bytes match
     * the bundled resource, so it is dead weight. A copy in the shared
     * content-addressed directory is never deleted, whatever the failure: a
     * concurrent JVM may have verified the same file and be loading it now, and
     * would then fail with "cannot open shared object" instead of its own load
     * error. The shared copy is re-verified (and re-extracted if corrupt) on the
     * next start. A load refused only because another class loader already holds
     * the library ("already loaded in another classloader") keeps its copy too.
     */
    static void loadExtracted(Extracted copy, NativeLibraryLoader systemLoad, TempFileDeleter deleter) {
        Path library = copy.library();
        try {
            systemLoad.load(library.toAbsolutePath().toString());
        } catch (UnsatisfiedLinkError loadFailure) {
            if (!copy.reusable() && !loadedByAnotherClassLoader(loadFailure)) {
                // Only this JVM's private temp directory is removed with the copy.
                deleteAfterFailedLoad(library, deleter);
                deleteAfterFailedLoad(library.getParent(), deleter);
            }
            throw loadFailure;
        }
    }

    /** An extracted library and whether its directory is the shared, reusable one. */
    record Extracted(Path library, boolean reusable) {}

    /** The JVM's "Native Library ... already loaded in another classloader" failure. */
    static boolean loadedByAnotherClassLoader(UnsatisfiedLinkError failure) {
        String message = failure.getMessage();
        return message != null && message.contains("already loaded in another classloader");
    }

    /**
     * The first {@code native/<platform>/<filename>} resource present among
     * {@code platforms} (most specific first, see
     * {@link NativePlatformDetector#candidatePlatforms}). On a musl JVM that
     * bundles only the plain {@code linux-<arch>} (glibc) library, that one is
     * returned with a WARN: it will most likely fail to load.
     *
     * @param open opens a classpath resource, {@code null} when absent
     * @throws BundledNativeAbsent when none is bundled (names every path tried)
     */
    static BundledResource resolveBundledResource(
            List<String> platforms, String filename, Function<String, InputStream> open) {
        for (int i = 0; i < platforms.size(); i++) {
            String path = "native/" + platforms.get(i) + "/" + filename;
            InputStream stream = open.apply(path);
            if (stream == null) {
                continue;
            }
            String preferred = platforms.get(0);
            if (i > 0 && preferred.endsWith(NativePlatformDetector.MUSL_SUFFIX)) {
                LOG.log(System.Logger.Level.WARNING,
                        "No musl native library bundled (native/" + preferred + "/" + filename
                                + "); loading the glibc build " + path + " on a musl libc JVM,"
                                + " which will most likely fail with UnsatisfiedLinkError. Bundle a"
                                + " *-linux-musl build under native/" + preferred + "/ (Gradle plugin:"
                                + " vespera.targets) or override the detection with -D"
                                + NativePlatformDetector.LIBC_PROPERTY + "=glibc.");
            }
            return new BundledResource(path, stream);
        }
        StringBuilder tried = new StringBuilder();
        for (String platform : platforms) {
            tried.append(tried.length() == 0 ? "" : ", ")
                    .append("native/").append(platform).append('/').append(filename);
        }
        throw new BundledNativeAbsent("Not found in JAR: " + tried);
    }

    /**
     * The system-library-path fallback after {@code absent}: when that fails
     * too, the error carries both causes — the bundled paths tried and the
     * platforms the classpath does bundle — not only "no X in
     * java.library.path".
     */
    static void loadFromSystemPath(
            String libraryName, BundledNativeAbsent absent, NativeLibraryLoader systemLoader) {
        try {
            systemLoader.load(libraryName);
        } catch (UnsatisfiedLinkError notOnLibraryPath) {
            UnsatisfiedLinkError combined = new UnsatisfiedLinkError("Cannot load native library '"
                    + libraryName + "': " + absent.getMessage() + " System library path fallback: "
                    + notOnLibraryPath.getMessage());
            combined.initCause(notOnLibraryPath);
            combined.addSuppressed(absent);
            throw combined;
        }
    }

    /**
     * Rewrap the JVM's "already loaded in another classloader" link error —
     * a second web-app deployment (or a hot redeploy) loading the same
     * native library from its own class loader — with actionable guidance;
     * any other error is returned unchanged.
     */
    static UnsatisfiedLinkError withDeploymentGuidance(UnsatisfiedLinkError failure, String libraryName) {
        String message = failure.getMessage();
        if (!loadedByAnotherClassLoader(failure)) {
            return failure;
        }
        UnsatisfiedLinkError guided = new UnsatisfiedLinkError(message
                + " — the vespera native library '" + libraryName + "' can be loaded by only ONE"
                + " class loader per JVM and cannot be unloaded. On a servlet container that"
                + " redeploys or hosts several web apps, put vespera-bridge and the native"
                + " library in the container's shared lib directory (e.g. Tomcat $CATALINA_BASE/lib)"
                + " instead of WEB-INF/lib, run one deployment per JVM, and restart the JVM"
                + " (not only the web app) to pick up a new native build.");
        guided.initCause(failure);
        return guided;
    }

    private static void closeQuietly(InputStream in) {
        if (in != null) {
            try {
                in.close();
            } catch (IOException ignored) {
                // nothing to report
            }
        }
    }

    /**
     * {@code vespera.native.dir} → {@code VESPERA_NATIVE_DIR} →
     * {@code <java.io.tmpdir>/vespera-<user.name component>} (see
     * {@link UserDirectoryName}); blank values are ignored.
     */
    static Path resolveBaseDir(UnaryOperator<String> properties, UnaryOperator<String> env) {
        String configured = properties.apply(NATIVE_DIR_PROPERTY);
        if (configured == null || configured.isBlank()) {
            configured = env.apply(NATIVE_DIR_ENV);
        }
        if (configured != null && !configured.isBlank()) {
            return Paths.get(configured.trim());
        }
        return Paths.get(properties.apply("java.io.tmpdir").trim())
                .resolve("vespera-" + UserDirectoryName.of(properties.apply("user.name")));
    }

    /** The current OS user from a trusted source only; fails closed (see {@link CurrentUser}). */
    static UserPrincipal currentUser() throws IOException {
        return CurrentUser.of();
    }


    /**
     * Extract (or reuse) the resource at
     * {@code baseDir/vespera-native-<sha256-prefix>/filename} and return that
     * path. Reads the resource once to hash it; reads it a second time only
     * when no verified copy exists yet.
     */
    static Path extract(String resourcePath, String filename, Path baseDir, ResourceOpener opener)
            throws IOException {
        return extractCopy(resourcePath, filename, baseDir, opener).library();
    }

    /** {@link #extract}, also telling whether the copy lives in the reusable directory. */
    static Extracted extractCopy(String resourcePath, String filename, Path baseDir, ResourceOpener opener)
            throws IOException {
        return extractCopy(resourcePath, filename, baseDir, opener, null);
    }

    /**
     * {@link #extractCopy(String, String, Path, ResourceOpener)} with the
     * bundled resource's digest already known from its {@link NativeDigestSidecar}
     * sidecar ({@code null}: hash the resource first, as without one). With
     * it, a warm start never reads the resource: the cached copy is hashed
     * against the sidecar digest once its size equals the jar entry's, and a
     * fresh extraction reads the resource once, hashing what it copies. A
     * sidecar the bundled library does not match (the cached copy's CRC-32
     * differs from the jar entry's, or the extracted bytes hash differently)
     * is stale: it is logged and the library the JAR really holds is the one
     * loaded. In the second case the bytes just extracted are published under
     * their own digest (no second read of the resource), and a
     * {@link StaleSidecarNote} in the cache directory the sidecar names makes
     * later starts skip the sidecar instead of extracting again: they cost
     * what a JAR without a sidecar costs (hash the resource, hash the copy).
     */
    static Extracted extractCopy(String resourcePath, String filename, Path baseDir, ResourceOpener opener,
            NativeDigestSidecar.BundledDigest sidecar) throws IOException {
        MessageDigest digest = messageDigest("SHA-256");
        byte[] resourceDigest;
        long resourceSize;
        if (sidecar != null) {
            resourceDigest = sidecar.sha256();
            resourceSize = sidecar.size();
        } else {
            try (InputStream in = opener.open()) {
                resourceSize = digestStream(in, digest, null);
                resourceDigest = digest.digest();
            }
        }
        String hex = HexFormat.of().formatHex(resourceDigest);
        NativeExtractionDir.ExtractionDir prepared = NativeExtractionDir.prepareDir(baseDir, cacheDirName(hex));
        Path dir = prepared.dir();
        Path target = dir.resolve(filename);

        // Only a verified-private directory may serve a cached copy: nobody
        // but this user can replace the file between this check and load.
        CRC32 crc = new CRC32();
        if (prepared.reusable() && verifiedCachedCopy(target, resourceSize, resourceDigest, digest, crc)) {
            if (sidecar != null && sidecar.crc() >= 0 && sidecar.crc() != crc.getValue()) {
                // The sidecar names this (older) copy; the JAR holds other bytes.
                NativeDigestSidecar.warnStale(resourcePath, "the cached copy it names has crc32="
                        + NativeDigestSidecar.crcHex(crc.getValue()) + " but the bundled library has crc32="
                        + NativeDigestSidecar.crcHex(sidecar.crc()));
                return extractCopy(resourcePath, filename, baseDir, opener, null);
            }
            return new Extracted(target, true);
        }
        if (sidecar != null && prepared.reusable() && StaleSidecarNote.present(dir, filename, sidecar)) {
            // An earlier start extracted the bundled library and found that
            // it does not hash to this sidecar: do not write it out again
            // just to learn the same thing.
            NativeDigestSidecar.warnStale(resourcePath,
                    "an earlier start found that the bundled library does not hash to it");
            return extractCopy(resourcePath, filename, baseDir, opener, null);
        }
        if (!prepared.reusable()) {
            target.toFile().deleteOnExit();
        }
        NativeExtractionSweep.sweepOrphanCopies(dir, filename, System.currentTimeMillis());
        Path temp = Files.createTempFile(dir, filename + ".", ".tmp");
        boolean published = false;
        try {
            long copiedBytes;
            try (InputStream in = opener.open();
                 DigestInputStream din = new DigestInputStream(in, digest)) {
                digest.reset();
                copiedBytes = Files.copy(din, temp, StandardCopyOption.REPLACE_EXISTING);
            }
            if (resourceSize >= 0) {
                // Unknown (-1) only for a sidecar digest without a jar entry size.
                requireMatchingSize(resourcePath, resourceSize, copiedBytes);
            }
            requireMatchingSize(resourcePath, copiedBytes, Files.size(temp));
            byte[] copiedDigest = digest.digest();
            boolean reusable = prepared.reusable();
            if (sidecar != null && !MessageDigest.isEqual(resourceDigest, copiedDigest)) {
                // A stale sidecar. Nothing is published under its digest, but
                // the bytes just written ARE the bundled library and their
                // digest is known now: they are published under that digest
                // (or the copy already cached there is used), instead of
                // reading and inflating the resource a second time.
                String actualHex = HexFormat.of().formatHex(copiedDigest);
                NativeDigestSidecar.warnStale(resourcePath, "the bundled library hashes to "
                        + actualHex.substring(0, DIGEST_PREFIX_HEX) + "..., not "
                        + hex.substring(0, DIGEST_PREFIX_HEX) + "...");
                if (reusable) {
                    StaleSidecarNote.write(dir, filename, sidecar);
                }
                NativeExtractionDir.ExtractionDir actual =
                        NativeExtractionDir.prepareDir(baseDir, cacheDirName(actualHex));
                target = actual.dir().resolve(filename);
                reusable = actual.reusable();
                resourceDigest = copiedDigest;
                if (reusable && verifiedCachedCopy(target, copiedBytes, copiedDigest, digest, null)) {
                    return new Extracted(target, true); // the temp copy goes in `finally`
                }
                if (!reusable) {
                    target.toFile().deleteOnExit();
                }
                NativeExtractionSweep.sweepOrphanCopies(actual.dir(), filename, System.currentTimeMillis());
            }
            requireMatchingDigest(resourcePath, resourceDigest, copiedDigest);
            if (Boolean.getBoolean("vespera.native.verifyExtractedDigest")) {
                requireMatchingDigest(resourcePath, resourceDigest, digestOfFile(temp, digest));
            }
            if (NativeExtractionDir.posixSupported(temp)) {
                // Owner read/execute only: not even this user's process can
                // rewrite the published library in place.
                Files.setPosixFilePermissions(temp, OWNER_READ_EXEC_FILE);
            }
            published = publish(temp, target, resourceDigest, digest);
            return new Extracted(target, reusable);
        } finally {
            if (!published) {
                deleteAfterFailedLoad(temp, Files::deleteIfExists);
            }
        }
    }

    /** The cache directory name of a library whose SHA-256 is {@code hex}. */
    private static String cacheDirName(String hex) {
        return "vespera-native-" + hex.substring(0, DIGEST_PREFIX_HEX);
    }

    /**
     * Atomically rename {@code temp} onto {@code target}. Returns {@code true}
     * when {@code temp} was consumed by the rename, {@code false} when a
     * concurrent JVM already published a verified copy (caller deletes temp).
     */
    private static boolean publish(Path temp, Path target, byte[] expected, MessageDigest digest)
            throws IOException {
        try {
            moveAtomically(temp, target);
            return true;
        } catch (IOException moveFailure) {
            // Lost the race (target appeared) or Windows refuses to replace a
            // DLL another JVM has loaded: reuse that file if it is intact.
            if (isVerifiedCopy(target, expected, digest, null)) {
                return false;
            }
            throw moveFailure;
        }
    }

    private static void moveAtomically(Path source, Path target) throws IOException {
        try {
            Files.move(source, target,
                    StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
        } catch (AtomicMoveNotSupportedException unsupported) {
            Files.move(source, target, StandardCopyOption.REPLACE_EXISTING);
        }
    }

    /**
     * Whether the cached {@code file} is the expected library: {@code size}
     * bytes long and hashing to {@code expected}. The size is checked first,
     * so a copy of another length is never read; {@code crc} receives the
     * CRC-32 of a file that was hashed.
     */
    static boolean verifiedCachedCopy(Path file, long size, byte[] expected, MessageDigest digest, CRC32 crc) {
        return hasExpectedSize(file, size) && isVerifiedCopy(file, expected, digest, crc);
    }

    /** Whether {@code file} is {@code size} bytes long ({@code size < 0}: unknown, always true). */
    private static boolean hasExpectedSize(Path file, long size) {
        if (size < 0) {
            return true;
        }
        try {
            return Files.size(file) == size;
        } catch (IOException unreadable) {
            return false;
        }
    }

    /** Whether {@code file} exists and its SHA-256 equals {@code expected}; its CRC-32 goes to {@code crc} if given. */
    static boolean isVerifiedCopy(Path file, byte[] expected, MessageDigest digest, CRC32 crc) {
        if (!Files.isRegularFile(file, LinkOption.NOFOLLOW_LINKS)) {
            return false;
        }
        try {
            return MessageDigest.isEqual(expected, digestOfFile(file, digest, crc));
        } catch (IOException unreadable) {
            return false;
        }
    }

    static MessageDigest messageDigest(String algorithm) {
        try {
            return MessageDigest.getInstance(algorithm);
        } catch (NoSuchAlgorithmException digestMissing) {
            throw new UnsatisfiedLinkError(
                    algorithm + " unavailable for native library verification: "
                            + digestMissing.getMessage());
        }
    }

    static void requireMatchingSize(String resourcePath, long copiedBytes, long extractedBytes) {
        if (copiedBytes != extractedBytes) {
            throw new UnsatisfiedLinkError("Native library extraction failed for " + resourcePath
                    + ": copied " + copiedBytes + " bytes but extracted file has "
                    + extractedBytes + " bytes.");
        }
    }

    static void requireMatchingDigest(
            String resourcePath, byte[] resourceDigest, byte[] extractedDigest) {
        if (!MessageDigest.isEqual(resourceDigest, extractedDigest)) {
            throw new UnsatisfiedLinkError(
                    "Native library integrity check failed for " + resourcePath
                            + ": extracted file does not match the bundled resource "
                            + "(corrupted or modified extraction).");
        }
    }

    static void deleteAfterFailedLoad(Path temp, TempFileDeleter deleter) {
        try {
            deleter.delete(temp);
        } catch (IOException deleteFailure) {
            // The load failure is more important; leaving the temp file behind
            // must not mask the root cause the caller is about to report.
        }
    }

    /** Hash {@code in} into {@code digest} (and its CRC-32 into {@code crc} when given); returns the byte count. */
    private static long digestStream(InputStream in, MessageDigest digest, CRC32 crc) throws IOException {
        digest.reset();
        if (crc != null) {
            crc.reset();
        }
        byte[] buf = new byte[64 * 1024];
        long total = 0;
        int n;
        while ((n = in.read(buf)) != -1) {
            digest.update(buf, 0, n);
            if (crc != null) {
                crc.update(buf, 0, n);
            }
            total += n;
        }
        return total;
    }

    private static byte[] digestOfFile(Path file, MessageDigest digest) throws IOException {
        return digestOfFile(file, digest, null);
    }

    private static byte[] digestOfFile(Path file, MessageDigest digest, CRC32 crc) throws IOException {
        try (InputStream fin = Files.newInputStream(file)) {
            digestStream(fin, digest, crc);
        }
        return digest.digest();
    }

    private static String detectOs() {
        return NativePlatformDetector.detectOs(System.getProperty("os.name", ""));
    }

    private static String detectArch() {
        return NativePlatformDetector.detectArch(System.getProperty("os.arch", ""));
    }

    private static String mapLibraryName(String os, String name) {
        return switch (os) {
            case "windows" -> name + ".dll";
            case "macos" -> "lib" + name + ".dylib";
            default -> "lib" + name + ".so";
        };
    }
}
