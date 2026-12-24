package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.attribute.PosixFileAttributes;
import java.nio.file.attribute.PosixFilePermission;
import java.nio.file.attribute.UserPrincipal;
import java.nio.file.attribute.UserPrincipalNotFoundException;
import java.util.Locale;
import java.util.Optional;

/**
 * "The current OS user" for the ownership checks of
 * {@link VesperaNativeLoader} — worked out <em>without</em> trusting the
 * directory those checks are still verifying.
 *
 * <p>The answer decides whether an extraction directory (and the library a
 * later {@code System.load} runs) belongs to this user, so a source another
 * local user can influence must never produce it: a probe file created in an
 * attacker-owned directory can be swapped for one the attacker owns between
 * its creation and {@code Files.getOwner}. The sources are tried in order:
 * <ol>
 *   <li>Linux: the owner of {@code /proc/self} on a {@code proc} file system
 *       — the kernel's answer (the process's effective uid), no file
 *       created; Windows: the account of the process's access token
 *       ({@link WindowsAccount}); macOS and others: the account of the
 *       effective uid the kernel lists the process with
 *       ({@link ProcessHandle});</li>
 *   <li>POSIX: the owner of a probe file created in {@code java.io.tmpdir}
 *       (sticky {@code /tmp}, a per-user temp directory on macOS: see
 *       {@link #trustedTmpdir});</li>
 *   <li>{@code user.name} looked up by the file system's principal lookup
 *       service;</li>
 * </ol>
 * When none of them answers (no procfs, no usable {@code java.io.tmpdir} —
 * read-only root file system containers — and no resolvable {@code user.name}),
 * the lookup fails closed with an {@link IOException} that points at
 * {@code -Dvespera.native.dir}. The directory being verified is never probed:
 * a probe file in a directory another user controls can be re-owned or
 * swapped while it is read. Answers are cached for the JVM.
 */
final class CurrentUser {

    /** The individual sources; replaceable by tests. */
    interface Sources {
        /** Kernel-reported owner of this process, or {@code null} where unavailable. */
        UserPrincipal processOwner() throws IOException;

        /** Owner of a probe file in {@code java.io.tmpdir}. */
        UserPrincipal tmpdirProbeOwner() throws IOException;

        /** {@code user.name} resolved to a principal, or {@code null}. */
        UserPrincipal userNameLookup() throws IOException;
    }

    /**
     * The account a Windows process runs as, by the {@code DOMAIN\name} its
     * access token's SID resolves to: the very text {@link Files#getOwner}
     * gives a file of that account (the raw SID on both sides when the domain
     * controller cannot be reached). Compared by that name, so no name is ever
     * looked up. {@code user.name} is no substitute: it is the
     * {@code USERNAME} variable or whatever a launcher set, it holds the
     * computer's name for a service running as {@code SYSTEM}, and an account
     * named like its computer resolves to the computer.
     */
    record WindowsAccount(String getName) implements UserPrincipal {}

    /**
     * Whether a file owned by {@code owner} is as good as {@code me}'s own. On
     * Windows that includes what the system's administrators own
     * ({@link NativeExtractionDir#osTrusted}): the files an elevated process
     * creates belong to the {@code Administrators} group instead of the user,
     * and nobody but an administrator can hand a file to one of them.
     */
    static boolean owns(UserPrincipal me, UserPrincipal owner) {
        return me instanceof WindowsAccount
                ? me.getName().equals(owner.getName()) || NativeExtractionDir.osTrusted(owner)
                : me.equals(owner);
    }

    static final Sources SYSTEM = new Sources() {
        @Override
        public UserPrincipal processOwner() throws IOException {
            String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
            if (!os.startsWith("linux")) {
                Optional<String> account = ProcessHandle.current().info().user();
                if (account.isEmpty()) {
                    return null;
                }
                return os.startsWith("windows") ? new WindowsAccount(account.get()) : principal(account.get());
            }
            Path proc = Paths.get("/proc");
            if (!Files.isDirectory(proc, LinkOption.NOFOLLOW_LINKS)
                    || !"proc".equals(Files.getFileStore(proc).type())) {
                return null;
            }
            // Follows the /proc/self link to /proc/<pid>, owned by the euid.
            return Files.getOwner(proc.resolve("self"));
        }

        @Override
        public UserPrincipal tmpdirProbeOwner() throws IOException {
            Path tmp = Paths.get(System.getProperty("java.io.tmpdir", "/tmp"));
            if (!NativeExtractionDir.posixSupported(tmp)) {
                return null; // Windows: a file of an elevated process does not name its user
            }
            UserPrincipal self = processOwner();
            if (self == null) {
                self = userNameLookup();
            }
            if (!trustedTmpdir(tmp, self)) {
                // Anyone could swap the probe in a directory another user controls: let
                // the principal lookup answer instead.
                return null;
            }
            return ownerOfProbe(Files.createTempFile(tmp, "vespera-owner-", ".probe"));
        }

        @Override
        public UserPrincipal userNameLookup() throws IOException {
            String name = System.getProperty("user.name");
            if (name == null || name.isBlank() || "?".equals(name)) {
                return null;
            }
            UserPrincipal found = principal(name);
            return found == null || NativeExtractionDir.posixSupported(Paths.get("")) ? found
                    : new WindowsAccount(found.getName());
        }

        /** The user called {@code name}, or {@code null}. */
        private UserPrincipal principal(String name) throws IOException {
            try {
                return FileSystems.getDefault().getUserPrincipalLookupService().lookupPrincipalByName(name);
            } catch (UserPrincipalNotFoundException unknown) {
                return null;
            }
        }
    };

    static volatile Sources sources = SYSTEM;

    private static volatile UserPrincipal cached;

    private CurrentUser() {}

    /** Forget the cached answer (tests). */
    static void resetCache() {
        cached = null;
    }

    /**
     * The current user, from a trusted source only. Fails closed (an
     * {@link IOException} naming {@code -Dvespera.native.dir}) when none is
     * available; the directory being verified is never consulted.
     */
    static UserPrincipal of() throws IOException {
        UserPrincipal known = cached;
        if (known != null) {
            return known;
        }
        IOException failures = new IOException("cannot determine the current user without probing"
                + " the extraction directory (no procfs owner, no usable java.io.tmpdir, no resolvable"
                + " user.name); point -D" + VesperaNativeLoader.NATIVE_DIR_PROPERTY + " or "
                + VesperaNativeLoader.NATIVE_DIR_ENV + " at a directory only this user can write to");
        UserPrincipal trusted = firstTrusted(sources, failures);
        if (trusted == null) {
            throw failures;
        }
        cached = trusted;
        return trusted;
    }

    private static UserPrincipal firstTrusted(Sources s, IOException failures) {
        try {
            UserPrincipal owner = s.processOwner();
            if (owner != null) {
                return owner;
            }
        } catch (IOException | SecurityException | UnsupportedOperationException e) {
            failures.addSuppressed(e);
        }
        try {
            // null = java.io.tmpdir is not trusted: the next source answers, the
            // directory being verified never does.
            UserPrincipal owner = s.tmpdirProbeOwner();
            if (owner != null) {
                return owner;
            }
        } catch (IOException | SecurityException | UnsupportedOperationException e) {
            failures.addSuppressed(e);
        }
        try {
            return s.userNameLookup();
        } catch (IOException | SecurityException | UnsupportedOperationException e) {
            failures.addSuppressed(e);
        }
        return null;
    }

    /**
     * Whether {@code java.io.tmpdir} may host the probe (POSIX only). It must be a
     * directory that is either root-owned and sticky ({@code /tmp}: no other
     * user can replace or delete a file it does not own), or owned by
     * {@code self} (the process's identity, {@code null} when unknown: then
     * untrusted) and not group/other-writable unless sticky. A directory
     * another user owns is never trusted, even when it is 0755: its owner can
     * rename the probe before it is read.
     */
    static boolean trustedTmpdir(Path dir, UserPrincipal self) throws IOException {
        PosixFileAttributes attrs = Files.readAttributes(dir, PosixFileAttributes.class);
        if (!attrs.isDirectory()) {
            return false;
        }
        boolean sticky = sticky(dir);
        if (sticky && "root".equals(attrs.owner().getName())) {
            return true;
        }
        boolean shared = attrs.permissions().contains(PosixFilePermission.GROUP_WRITE)
                || attrs.permissions().contains(PosixFilePermission.OTHERS_WRITE);
        return self != null && self.equals(attrs.owner()) && (!shared || sticky);
    }

    /** The sticky bit, read through the {@code unix} view (absent on some file systems: not sticky). */
    private static boolean sticky(Path dir) throws IOException {
        try {
            return Files.getAttribute(dir, "unix:mode") instanceof Integer bits
                    && (bits & 01000) != 0;
        } catch (UnsupportedOperationException | IllegalArgumentException noUnixView) {
            return false;
        }
    }

    private static UserPrincipal ownerOfProbe(Path probe) throws IOException {
        try {
            return Files.getOwner(probe, LinkOption.NOFOLLOW_LINKS);
        } finally {
            Files.deleteIfExists(probe);
        }
    }
}
