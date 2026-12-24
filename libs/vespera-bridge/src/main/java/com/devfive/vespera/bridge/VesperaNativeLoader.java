package com.devfive.vespera.bridge;

import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.Charset;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.InvalidPathException;
import java.nio.file.LinkOption;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardCopyOption;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileAttribute;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HexFormat;
import java.util.List;
import java.util.function.Function;
import java.util.function.Supplier;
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
        private String message;
        /** Completes {@link #message} when somebody reads it; {@code null} once it did. */
        private transient Supplier<String> explanation;

        BundledNativeAbsent(String message) {
            this(message, null);
        }

        /**
         * With an {@code explanation} worked out only when the message is read:
         * listing what the classpath does bundle takes some sixty resource
         * lookups, which a library found on the system path has no use for.
         */
        BundledNativeAbsent(String message, Supplier<String> explanation) {
            this.message = message;
            this.explanation = explanation;
        }

        @Override
        public String getMessage() {
            Supplier<String> pending = explanation;
            if (pending != null) {
                message += pending.get();
                explanation = null;
            }
            return message;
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

    /** The bundled resource chosen by {@link #resolveBundledResource}, as {@code find} returned it. */
    record BundledResource<T>(String path, T found) {}

    static void loadBundled(String libraryName) {
        String filename = mapLibraryName(detectOs(), libraryName);
        List<String> platforms = NativePlatformDetector.hostCandidatePlatforms(null);
        Start start = new Start(VesperaBridge.class.getClassLoader(), filename);
        BundledResource<NativeDigestSidecar.Located> bundled;
        try {
            bundled = resolveBundledResource(platforms, filename, start);
        } catch (BundledNativeAbsent absent) {
            throw new BundledNativeAbsent(absent.getMessage(), () -> BundledNativeIndex.describe(
                    platforms.get(0), filename, BundledNativeIndex.scan(start.loader, filename)));
        }
        start.resourcePath = bundled.path();
        String nativeDir = System.getProperty(NATIVE_DIR_PROPERTY);
        start.baseDir = resolveExtractionBaseDir(nativeDir,
                nativeDir == null || nativeDir.isBlank() ? System.getenv(NATIVE_DIR_ENV) : null,
                System.getProperty("java.io.tmpdir"), System.getProperty("user.name"));
        // A bundled digest sidecar spares a warm start the inflate + hash of the resource.
        start.sidecar = NativeDigestSidecar.read(bundled.found().url(), start.resourcePath);
        Extracted loaded;
        try {
            // Claimed before the load: no sweep of unused cache directories removes it.
            loaded = NativeCacheSweep.extractAndClaim(start, System.currentTimeMillis());
        } catch (IOException e) {
            UnsatisfiedLinkError ule = new UnsatisfiedLinkError("Extract failed: " + e.getMessage()
                    + " (extraction dir " + start.baseDir + "; override with -D" + NATIVE_DIR_PROPERTY
                    + " or " + NATIVE_DIR_ENV + ")");
            ule.initCause(e);
            throw ule;
        }
        String library = loaded.library().toAbsolutePath().toString();
        try {
            System.load(library);
        } catch (UnsatisfiedLinkError notLoaded) {
            deleteUnloadable(loaded, notLoaded, Files::deleteIfExists);
            NativeCacheSweep.release(loaded.library().getParent()); // not in use by this JVM after all
            throw withDirectoryGuidance(notLoaded, library, System.getProperty("sun.jnu.encoding"));
        }
        // Off the start-up path: the library is loaded, cleanup is best effort.
        start.loaded = loaded;
        NativeExtractionSweep.startBackground(start);
    }

    /**
     * What the steps of {@link #loadBundled} ask back for. One class with a
     * name instead of a lambda for each question: a JVM generates and links a
     * class for every lambda (and every {@code +} of strings) it comes across,
     * and one that has met none before, a plain {@code java} without Spring,
     * takes longer over that than over hashing the library.
     */
    private static final class Start implements Function<String, NativeDigestSidecar.Located>,
            ResourceOpener, NativeCacheSweep.Extractor, Runnable {
        final ClassLoader loader;
        final String filename;
        String resourcePath;
        Path baseDir;
        NativeDigestSidecar.BundledDigest sidecar;
        Extracted loaded;

        Start(ClassLoader loader, String filename) {
            this.loader = loader;
            this.filename = filename;
        }

        /** The library at {@code path}: located, not opened, a warm start with a sidecar never reads it. */
        @Override
        public NativeDigestSidecar.Located apply(String path) {
            return NativeDigestSidecar.locate(loader, path);
        }

        @Override
        public InputStream open() throws IOException {
            InputStream in = loader.getResourceAsStream(resourcePath);
            if (in == null) {
                throw new IOException("bundled resource disappeared: " + resourcePath);
            }
            return in;
        }

        @Override
        public Extracted extract() throws IOException {
            return extractCopy(resourcePath, filename, baseDir, this, sidecar);
        }

        /** The cleanup after the load. */
        @Override
        public void run() {
            NativeExtractionSweep.cleanupAfterLoad(
                    System.getProperty("java.io.tmpdir"), loaded, System.currentTimeMillis());
        }
    }

    /**
     * {@link #resolveBaseDir}, with a path the file system rejects (literal
     * quotes from a Windows shell: {@code -Dvespera.native.dir="C:\native"})
     * turned into the usual {@link UnsatisfiedLinkError} naming the settings
     * to fix instead of a raw {@link InvalidPathException}.
     */
    static Path resolveExtractionBaseDir(String property, String variable, String tmpdir, String userName) {
        try {
            return resolveBaseDir(property, variable, tmpdir, userName);
        } catch (InvalidPathException invalid) {
            UnsatisfiedLinkError ule = new UnsatisfiedLinkError("Invalid native extraction directory: "
                    + invalid.getMessage() + " (set -D" + NATIVE_DIR_PROPERTY + " or " + NATIVE_DIR_ENV
                    + " to a valid directory path, or fix java.io.tmpdir)");
            ule.initCause(invalid);
            throw ule;
        }
    }

    /**
     * After {@code System.load} refused the verified extracted copy. A private
     * copy that cannot be loaded here is deleted with its temp directory: its
     * bytes match the bundled resource, so it is dead weight. A copy in the shared
     * content-addressed directory is never deleted, whatever the failure: a
     * concurrent JVM may have verified the same file and be loading it now, and
     * would then fail with "cannot open shared object" instead of its own load
     * error. The shared copy is re-verified (and re-extracted if corrupt) on the
     * next start. A load refused only because another class loader already holds
     * the library ("already loaded in another classloader") keeps its copy too.
     */
    static void deleteUnloadable(Extracted copy, UnsatisfiedLinkError loadFailure, TempFileDeleter deleter) {
        if (!copy.reusable() && !loadedByAnotherClassLoader(loadFailure)) {
            // Only this JVM's private temp directory is removed with the copy.
            deleteAfterFailedLoad(copy.library(), deleter);
            deleteAfterFailedLoad(copy.library().getParent(), deleter);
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
     * @param find finds a classpath resource, {@code null} when absent
     * @throws BundledNativeAbsent when none is bundled (names every path tried)
     */
    static <T> BundledResource<T> resolveBundledResource(
            List<String> platforms, String filename, Function<String, T> find) {
        for (int i = 0; i < platforms.size(); i++) {
            String path = String.join("/", "native", platforms.get(i), filename);
            T found = find.apply(path);
            if (found == null) {
                continue;
            }
            String preferred = platforms.get(0);
            if (i > 0 && preferred.endsWith(NativePlatformDetector.MUSL_SUFFIX)) {
                BridgeLog.LOG.log(System.Logger.Level.WARNING,
                        "No musl native library bundled (native/" + preferred + "/" + filename
                                + "); loading the glibc build " + path + " on a musl libc JVM,"
                                + " which will most likely fail with UnsatisfiedLinkError. Bundle a"
                                + " *-linux-musl build under native/" + preferred + "/ (Gradle plugin:"
                                + " vespera.targets) or override the detection with -D"
                                + NativePlatformDetector.LIBC_PROPERTY + "=glibc.");
            }
            return new BundledResource<>(path, found);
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

    /**
     * Say so when the extraction directory, not the library, is why the copy at
     * {@code path} does not load, and what to do about it; any other error is
     * returned unchanged. Two cases: the file system is mounted {@code noexec}
     * (the dynamic linker may not map the file), and a path the ANSI code page
     * ({@code encoding}) cannot express: the JVM hands Windows the path in it,
     * with a {@code ?} for each character it lacks, and then blames the
     * "dependent libraries" of a file that does not exist.
     */
    static UnsatisfiedLinkError withDirectoryGuidance(UnsatisfiedLinkError failure, String path, String encoding) {
        String message = failure.getMessage();
        if (message == null) {
            return failure;
        }
        String reason;
        String remedy;
        if (message.contains("failed to map segment from shared object")
                || message.contains("Operation not permitted")) {
            reason = "the file system it was extracted to does not let files be executed (a noexec mount?)";
            remedy = "on a file system that does";
        } else if (!message.contains(path) && !encodable(path, encoding)) {
            reason = "this JVM passes library paths to the operating system in the encoding " + encoding
                    + ", which cannot express '" + path + "', so another file was looked for";
            remedy = "whose path is plain ASCII";
        } else {
            return failure;
        }
        UnsatisfiedLinkError guided = new UnsatisfiedLinkError(message + " — " + reason + ". Point -D"
                + NATIVE_DIR_PROPERTY + " or " + NATIVE_DIR_ENV + " at a directory " + remedy + ".");
        guided.initCause(failure);
        return guided;
    }

    private static boolean encodable(String path, String encoding) {
        try {
            return encoding == null || Charset.forName(encoding).newEncoder().canEncode(path);
        } catch (IllegalArgumentException | UnsupportedOperationException unknown) {
            return true;
        }
    }

    /**
     * {@code vespera.native.dir} → {@code VESPERA_NATIVE_DIR} →
     * {@code <java.io.tmpdir>/vespera-<user.name component>} (see
     * {@link UserDirectoryName}); blank values are ignored.
     */
    static Path resolveBaseDir(String property, String variable, String tmpdir, String userName) {
        String configured = property == null || property.isBlank() ? variable : property;
        if (configured != null && !configured.isBlank()) {
            return Paths.get(configured.trim());
        }
        return Paths.get(tmpdir.trim()).resolve("vespera-".concat(UserDirectoryName.of(userName)));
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
                resourceSize = digestStream(in, null, digest, null);
                resourceDigest = digest.digest();
            }
        }
        String hex = HexFormat.of().formatHex(resourceDigest);
        NativeExtractionDir.ExtractionDir prepared = NativeExtractionDir.prepareDir(baseDir, cacheDirName(hex));
        Path dir = prepared.dir();
        Path target = dir.resolve(filename);

        // Only a verified-private directory may serve a cached copy: nobody
        // but this user can replace the file between this check and load.
        CRC32 crc = sidecar != null && sidecar.crc() >= 0 ? new CRC32() : null;
        if (prepared.reusable() && verifiedCachedCopy(target, resourceSize, resourceDigest, digest, crc)) {
            if (crc != null && sidecar.crc() != crc.getValue()) {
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
        Path temp = newCopy(dir, filename);
        boolean published = false;
        try {
            long copiedBytes;
            try (OutputStream out = new FileOutputStream(temp.toString()); InputStream in = opener.open()) {
                copiedBytes = digestStream(in, out, digest, null);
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
                Files.setPosixFilePermissions(temp, PosixFilePermissions.fromString("r-x------"));
            }
            published = publish(temp, target, resourceDigest, digest);
            return new Extracted(target, reusable);
        } finally {
            if (!published) {
                deleteAfterFailedLoad(temp, Files::deleteIfExists);
            }
        }
    }

    /**
     * Create the file in {@code dir} the library is written to before it gets
     * its name (one {@link NativeExtractionSweep#sweepOrphanCopies} knows).
     * Not with {@code Files.createTempFile}: in a directory nobody else can
     * write to there is nobody to guess the name, and the first secure random
     * number of a JVM costs Windows some 70 ms (it is seeded from the network
     * interfaces and a listing of the temp directory).
     */
    private static Path newCopy(Path dir, String filename) throws IOException {
        FileAttribute<?>[] attrs = NativeExtractionDir.posixSupported(dir)
                ? NativeExtractionDir.withMode("rw-------") : new FileAttribute<?>[0];
        for (long number = System.nanoTime(); ; number++) {
            Path path = dir.resolve(String.join(".", filename, Long.toUnsignedString(number), "tmp"));
            try {
                return Files.createFile(path, attrs);
            } catch (FileAlreadyExistsException taken) {
                // By another JVM or class loader extracting at the same moment.
            }
        }
    }

    /** The cache directory name of a library whose SHA-256 is {@code hex}. */
    private static String cacheDirName(String hex) {
        return NativeCacheSweep.DIR_PREFIX.concat(hex.substring(0, DIGEST_PREFIX_HEX));
    }

    /** How long a rename Windows refuses is tried again. */
    private static final long PUBLISH_WAIT_MILLIS = 5_000;

    /**
     * Atomically rename {@code temp} onto {@code target}. Returns {@code true}
     * when {@code temp} was consumed by the rename, {@code false} when a
     * concurrent JVM already published a verified copy (caller deletes temp).
     * Windows refuses the rename while a virus scanner or an indexer has the
     * new file open without sharing deletion: it is tried again for up to
     * {@value #PUBLISH_WAIT_MILLIS} ms.
     */
    private static boolean publish(Path temp, Path target, byte[] expected, MessageDigest digest)
            throws IOException {
        long start = System.nanoTime();
        for (long pause = 10; ; pause = Math.min(2 * pause, 250)) {
            try {
                moveAtomically(temp, target);
                return true;
            } catch (IOException moveFailure) {
                // Lost the race (target appeared) or Windows refuses to replace a
                // DLL another JVM has loaded: reuse that file if it is intact.
                if (isVerifiedCopy(target, expected, digest, null)) {
                    return false;
                }
                if (NativeExtractionDir.posixSupported(temp)
                        || System.nanoTime() - start > PUBLISH_WAIT_MILLIS * 1_000_000L || !paused(pause)) {
                    throw moveFailure;
                }
            }
        }
    }

    private static boolean paused(long millis) {
        try {
            Thread.sleep(millis);
            return true;
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            return false;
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
        try {
            BasicFileAttributes attrs =
                    Files.readAttributes(file, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
            return attrs.isRegularFile() && (size < 0 || attrs.size() == size)
                    && MessageDigest.isEqual(expected, digestOfFile(file, digest, crc));
        } catch (IOException absentOrUnreadable) {
            return false;
        }
    }

    /** {@link #verifiedCachedCopy} of a file whose size is not known beforehand. */
    static boolean isVerifiedCopy(Path file, byte[] expected, MessageDigest digest, CRC32 crc) {
        return verifiedCachedCopy(file, -1, expected, digest, crc);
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

    /**
     * Hash {@code in} into {@code digest} (and its CRC-32 into {@code crc} when
     * given), copying it to {@code out} when given; returns the byte count. The
     * files on both ends are {@code java.io} streams on purpose: those of
     * {@link Files} leave the calling thread a direct buffer of the chunk's
     * size for as long as it lives, and a {@code FileChannel} fails in a thread
     * that is interrupted.
     */
    private static long digestStream(InputStream in, OutputStream out, MessageDigest digest, CRC32 crc)
            throws IOException {
        digest.reset();
        if (crc != null) {
            crc.reset();
        }
        byte[] buf = new byte[64 * 1024];
        long total = 0;
        int n;
        while ((n = in.readNBytes(buf, 0, buf.length)) > 0) {
            digest.update(buf, 0, n);
            if (crc != null) {
                crc.update(buf, 0, n);
            }
            if (out != null) {
                out.write(buf, 0, n);
            }
            total += n;
        }
        return total;
    }

    private static byte[] digestOfFile(Path file, MessageDigest digest) throws IOException {
        return digestOfFile(file, digest, null);
    }

    private static byte[] digestOfFile(Path file, MessageDigest digest, CRC32 crc) throws IOException {
        try (InputStream fin = new FileInputStream(file.toString())) {
            digestStream(fin, null, digest, crc);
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
            case "windows" -> name.concat(".dll");
            case "macos" -> "lib".concat(name).concat(".dylib");
            default -> "lib".concat(name).concat(".so");
        };
    }
}
