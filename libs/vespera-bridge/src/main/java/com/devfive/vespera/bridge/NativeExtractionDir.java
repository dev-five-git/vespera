package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.attribute.AclEntry;
import java.nio.file.attribute.AclEntryFlag;
import java.nio.file.attribute.AclEntryPermission;
import java.nio.file.attribute.AclEntryType;
import java.nio.file.attribute.AclFileAttributeView;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.PosixFileAttributes;
import java.nio.file.attribute.PosixFilePermission;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.util.EnumSet;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.function.Predicate;

/**
 * The directory a bundled native library is extracted into, and the checks
 * that make a cached copy in it trustworthy: private to the current user on
 * POSIX (mode, owner, ancestors) and by owner + ACL elsewhere (Windows). Split
 * out of {@link VesperaNativeLoader}, whose class documentation describes the
 * rules; a directory that fails them is replaced by a fresh temp directory
 * for this JVM only.
 */
final class NativeExtractionDir {

    private static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());

    static final Set<PosixFilePermission> OWNER_ONLY_DIR =
            PosixFilePermissions.fromString("rwx------");

    private static final String NATIVE_DIR_PROPERTY = VesperaNativeLoader.NATIVE_DIR_PROPERTY;

    private NativeExtractionDir() {}

    private static UserPrincipal currentUser() throws IOException {
        return CurrentUser.of();
    }

    /** Where to extract and whether a cached copy found there may be trusted. */
    record ExtractionDir(Path dir, boolean reusable) {}

    /**
     * Thrown when a directory exists but is not private to the current user
     * (symbolic link, foreign owner, group/other-writable).
     */
    static final class UnsafeDirectoryException extends IOException {
        UnsafeDirectoryException(String message) {
            super(message);
        }
    }

    static boolean posixSupported(Path dir) {
        return dir.getFileSystem().supportedFileAttributeViews().contains("posix");
    }

    /**
     * Create (if needed) and verify {@code baseDir/hashDirName}.  On POSIX a
     * failure to obtain a verified-private directory falls back to a fresh
     * private temp directory for this JVM ({@code reusable == false}).
     */
    static ExtractionDir prepareDir(Path baseDir, String hashDirName) throws IOException {
        if (!posixSupported(baseDir)) {
            return prepareAclDir(baseDir, hashDirName);
        }
        try {
            createPrivateDirectories(baseDir);
            requirePrivateDirectory(baseDir);
            // Resolve once and use the real path from here on (hash dir,
            // digest check, System.load): the ancestors checked are then the
            // ones the library is loaded through. A symbolic link in the
            // middle of the configured path (`/shared/app` -> a private
            // tree) would otherwise be checked as its target while the load
            // still went by name through a group-writable `/shared`, where
            // another user could swap the link after the digest check.
            Path realBase = baseDir.toRealPath();
            requireSafeAncestors(realBase);
            Path dir = realBase.resolve(hashDirName);
            try {
                Files.createDirectory(dir, PosixFilePermissions.asFileAttribute(OWNER_ONLY_DIR));
            } catch (FileAlreadyExistsException exists) {
                // Verified below.
            }
            requirePrivateDirectory(dir);
            return new ExtractionDir(dir, true);
        } catch (IOException | SecurityException notPrivate) {
            Path fresh = freshTempDir(baseDir.resolve(hashDirName), notPrivate,
                    PosixFilePermissions.asFileAttribute(OWNER_ONLY_DIR));
            fresh.toFile().deleteOnExit();
            LOG.log(System.Logger.Level.WARNING, "vespera: native extraction directory "
                    + baseDir.resolve(hashDirName) + " is not private to this user ("
                    + notPrivate.getMessage() + "); extracting into " + fresh
                    + " for this JVM only (no reuse). Point -D" + NATIVE_DIR_PROPERTY
                    + " at a directory owned by this user with mode 0700.");
            return new ExtractionDir(fresh, false);
        }
    }

    /**
     * Non-POSIX (Windows) counterpart of the POSIX checks: the base and hash
     * directories must be real directories (no symbolic link / junction),
     * owned by the current user, and their ACL must not grant write-like
     * rights to anyone but the owner, {@code SYSTEM} or
     * {@code Administrators} (see {@link #aclProblem} for the unresolved-SID
     * rule: an inherited stale grant does not count).  Otherwise — e.g. a directory another user
     * created first under a shared {@code java.io.tmpdir} to plant a DLL — the
     * library goes into a fresh, randomly named temp directory for this JVM
     * only.
     */
    static ExtractionDir prepareAclDir(Path baseDir, String hashDirName) throws IOException {
        Path dir = baseDir.resolve(hashDirName);
        try {
            Files.createDirectories(baseDir);
            requireOwnedAclDirectory(baseDir);
            // As on POSIX: extract and load through the path that was checked.
            dir = baseDir.toRealPath().resolve(hashDirName);
            try {
                Files.createDirectory(dir);
            } catch (FileAlreadyExistsException exists) {
                // Verified below.
            }
            requireOwnedAclDirectory(dir);
            return new ExtractionDir(dir, true);
        } catch (IOException | SecurityException | UnsupportedOperationException notPrivate) {
            Path fresh = freshTempDir(dir, notPrivate);
            fresh.toFile().deleteOnExit();
            LOG.log(System.Logger.Level.WARNING, "vespera: native extraction directory " + dir
                    + " is not private to this user (" + notPrivate.getMessage()
                    + "); extracting into " + fresh + " for this JVM only (no reuse). Point -D"
                    + NATIVE_DIR_PROPERTY + " at a directory only this user can write to.");
            return new ExtractionDir(fresh, false);
        }
    }

    /** ACL rights that let a principal add, replace or re-permission files in a directory. */
    private static final Set<AclEntryPermission> WRITE_LIKE = EnumSet.of(
            AclEntryPermission.WRITE_DATA, AclEntryPermission.APPEND_DATA,
            AclEntryPermission.DELETE_CHILD, AclEntryPermission.DELETE,
            AclEntryPermission.WRITE_ACL, AclEntryPermission.WRITE_OWNER);

    static void requireOwnedAclDirectory(Path dir) throws IOException {
        BasicFileAttributes attrs =
                Files.readAttributes(dir, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        if (attrs.isSymbolicLink() || attrs.isOther() || !attrs.isDirectory()) {
            throw new UnsafeDirectoryException(dir + " is a link/junction or not a directory");
        }
        UserPrincipal owner = Files.getOwner(dir, LinkOption.NOFOLLOW_LINKS);
        UserPrincipal me = currentUser();
        if (!owner.equals(me)) {
            throw new UnsafeDirectoryException(
                    dir + " is owned by " + owner.getName() + ", not " + me.getName());
        }
        AclFileAttributeView acl =
                Files.getFileAttributeView(dir, AclFileAttributeView.class, LinkOption.NOFOLLOW_LINKS);
        if (acl == null) {
            throw new UnsafeDirectoryException(dir + " has no ACL to verify");
        }
        Set<UserPrincipal> trusted = trustedPrincipals(dir, owner, me);
        String problem = aclProblem(acl.getAcl(), p -> trusted.contains(p) || isWellKnownAdmin(p),
                parentAcl(dir));
        if (problem != null) {
            throw new UnsafeDirectoryException(dir + ": " + problem);
        }
    }

    /**
     * Whether the ACL of {@code dir} (owned by {@code owner}) grants write-like
     * rights to no principal but the owner, {@code me}, {@code SYSTEM} and
     * {@code Administrators}: the {@link #requireOwnedAclDirectory} rule as a
     * predicate, for {@link CurrentUser} to judge a non-POSIX temp directory.
     */
    static boolean aclTrustedFor(Path dir, UserPrincipal owner, UserPrincipal me) throws IOException {
        AclFileAttributeView acl =
                Files.getFileAttributeView(dir, AclFileAttributeView.class, LinkOption.NOFOLLOW_LINKS);
        if (acl == null) {
            return false;
        }
        Set<UserPrincipal> trusted = trustedPrincipals(dir, owner, me);
        return aclProblem(acl.getAcl(), p -> trusted.contains(p) || isWellKnownAdmin(p),
                parentAcl(dir)) == null;
    }

    /**
     * The ACL of {@code dir}'s parent, against which {@link #aclProblem} tells
     * an inherited entry from an explicit one. An unreadable parent yields no
     * entries, so every entry then counts as explicit (the strict reading).
     */
    private static List<AclEntry> parentAcl(Path dir) {
        Path parent = dir.toAbsolutePath().getParent();
        if (parent == null) {
            return List.of();
        }
        try {
            AclFileAttributeView view = Files.getFileAttributeView(parent, AclFileAttributeView.class);
            return view == null ? List.of() : view.getAcl();
        } catch (IOException | SecurityException unreadable) {
            return List.of();
        }
    }

    /**
     * Why {@code acl} lets an untrusted principal write into the directory,
     * or {@code null}.  Inherit-only entries (which only apply to new
     * children, e.g. {@code CREATOR OWNER}), {@code DENY} entries and
     * app-container / capability SIDs ({@link #isCapabilitySid}, {@code S-1-15-...},
     * no user can log on as them) are ignored.
     *
     * <p>A principal Windows cannot resolve to a name (a raw {@code S-1-...}
     * SID, e.g. a domain account that is unreachable right now) is untrusted
     * like a named one when its write-like rights are explicit on this
     * directory. When the same grant is inherited from {@code parentAcl} (a
     * stale SID on {@code %TEMP%} that every new child directory picks up) it is
     * not: that is the normal state of many domain-joined machines, and
     * refusing it would fall back to a fresh copy on every start.
     */
    static String aclProblem(List<AclEntry> acl, Predicate<UserPrincipal> trusted,
            List<AclEntry> parentAcl) {
        for (AclEntry entry : acl) {
            if (entry.type() != AclEntryType.ALLOW
                    || entry.flags().contains(AclEntryFlag.INHERIT_ONLY)
                    || isCapabilitySid(entry.principal())
                    || trusted.test(entry.principal())
                    || (isUnresolvedSid(entry.principal()) && inheritedFrom(entry, parentAcl))) {
                continue;
            }
            for (AclEntryPermission permission : entry.permissions()) {
                if (WRITE_LIKE.contains(permission)) {
                    return entry.principal().getName() + " is granted " + permission;
                }
            }
        }
        return null;
    }

    private static Set<UserPrincipal> trustedPrincipals(Path dir, UserPrincipal owner, UserPrincipal me) {
        Set<UserPrincipal> trusted = new HashSet<>();
        trusted.add(owner);
        trusted.add(me);
        for (String name : WELL_KNOWN_ADMINS) {
            try {
                trusted.add(dir.getFileSystem().getUserPrincipalLookupService().lookupPrincipalByName(name));
            } catch (IOException | UnsupportedOperationException unknown) {
                // Localised or unavailable: isWellKnownAdmin's name check still applies.
            }
        }
        return trusted;
    }

    private static final String[] WELL_KNOWN_ADMINS = {"NT AUTHORITY\\SYSTEM", "BUILTIN\\Administrators"};

    /** A principal Windows lists by raw SID because it resolves to no name. */
    static boolean isUnresolvedSid(UserPrincipal principal) {
        return principal.getName().startsWith("S-1-");
    }

    /**
     * Whether {@code entry} is already granted by {@code parentAcl}: the same
     * principal and type with at least its permissions. Windows copies an
     * inherited entry into the child unchanged apart from its inheritance flags,
     * and the Java API does not expose the inherited bit, so this comparison is
     * how an inherited entry is recognised.
     */
    static boolean inheritedFrom(AclEntry entry, List<AclEntry> parentAcl) {
        for (AclEntry parent : parentAcl) {
            if (parent.type() == entry.type()
                    && parent.principal().getName().equals(entry.principal().getName())
                    && parent.permissions().containsAll(entry.permissions())) {
                return true;
            }
        }
        return false;
    }

    /**
     * {@code S-1-15-*}: app-container and capability SIDs (for example
     * {@code ALL APPLICATION PACKAGES}), which Windows lists by raw SID. They
     * are not accounts, so nothing can log on as them.
     */
    static boolean isCapabilitySid(UserPrincipal principal) {
        return principal.getName().startsWith("S-1-15-");
    }

    /** {@code SYSTEM} / {@code Administrators} by (English) account name. */
    static boolean isWellKnownAdmin(UserPrincipal principal) {
        String name = principal.getName();
        for (String admin : WELL_KNOWN_ADMINS) {
            if (admin.equalsIgnoreCase(name)) {
                return true;
            }
        }
        return false;
    }

    private static void createPrivateDirectories(Path dir) throws IOException {
        if (Files.exists(dir, LinkOption.NOFOLLOW_LINKS)) {
            return;
        }
        Path parent = dir.toAbsolutePath().getParent();
        if (parent != null && !Files.exists(parent)) {
            Files.createDirectories(
                    parent, PosixFilePermissions.asFileAttribute(OWNER_ONLY_DIR));
        }
        try {
            Files.createDirectory(dir, PosixFilePermissions.asFileAttribute(OWNER_ONLY_DIR));
        } catch (FileAlreadyExistsException raced) {
            // Verified by the caller.
        }
    }

    /**
     * Require {@code dir} to be a real directory (not a symbolic link) owned
     * by the current user and not writable by group or others.
     */
    static void requirePrivateDirectory(Path dir) throws IOException {
        PosixFileAttributes attrs =
                Files.readAttributes(dir, PosixFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        if (attrs.isSymbolicLink() || !attrs.isDirectory()) {
            throw new UnsafeDirectoryException(dir + " is a symbolic link or not a directory");
        }
        // Mode first: a group/other-writable directory is rejected before
        // anything else looks at it.
        Set<PosixFilePermission> perms = attrs.permissions();
        if (perms.contains(PosixFilePermission.GROUP_WRITE)
                || perms.contains(PosixFilePermission.OTHERS_WRITE)) {
            throw new UnsafeDirectoryException(dir + " is group/other-writable ("
                    + PosixFilePermissions.toString(perms) + ")");
        }
        UserPrincipal me = currentUser();
        if (!attrs.owner().equals(me)) {
            throw new UnsafeDirectoryException(
                    dir + " is owned by " + attrs.owner().getName() + ", not " + me.getName());
        }
    }

    /**
     * POSIX: no other user can swap a component of the path to
     * {@code baseDir} (a private directory inside a group-writable
     * {@code /shared/apps} could be renamed away and replaced, and
     * {@code System.load} resolves the path by name). Every ancestor of its
     * real path is owned by this user or {@code root} and is not
     * group/other-writable unless it has the sticky bit ({@code /tmp}, where
     * only an entry's owner may rename it — the next component is checked
     * for its owner in turn).
     */
    static void requireSafeAncestors(Path baseDir) throws IOException {
        UserPrincipal me = currentUser();
        for (Path dir = baseDir.toRealPath().getParent(); dir != null; dir = dir.getParent()) {
            PosixFileAttributes attrs =
                    Files.readAttributes(dir, PosixFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
            String owner = attrs.owner().getName();
            if (!attrs.owner().equals(me) && !"root".equals(owner)) {
                throw new UnsafeDirectoryException(
                        dir + " (an ancestor of " + baseDir + ") is owned by " + owner);
            }
            Set<PosixFilePermission> perms = attrs.permissions();
            if ((perms.contains(PosixFilePermission.GROUP_WRITE)
                    || perms.contains(PosixFilePermission.OTHERS_WRITE)) && !sticky(dir)) {
                throw new UnsafeDirectoryException(dir + " (an ancestor of " + baseDir
                        + ") is group/other-writable without the sticky bit ("
                        + PosixFilePermissions.toString(perms) + ")");
            }
        }
    }

    /** Whether {@code dir} has the sticky bit ({@code false} when the file system cannot tell). */
    static boolean sticky(Path dir) {
        try {
            return Files.getAttribute(dir, "unix:mode", LinkOption.NOFOLLOW_LINKS) instanceof Integer mode
                    && (mode & 01000) != 0;
        } catch (IOException | UnsupportedOperationException | IllegalArgumentException unknown) {
            return false;
        }
    }

    /**
     * A fresh, randomly named directory in {@code java.io.tmpdir} for this
     * JVM only (the fallback when {@code notPrivate} rejected the configured
     * one). When the system temp directory is unusable too, the failure
     * names both problems instead of only the temp-directory one.
     */
    private static Path freshTempDir(Path rejected, Exception notPrivate,
            java.nio.file.attribute.FileAttribute<?>... attrs) throws IOException {
        try {
            return Files.createTempDirectory(NativeExtractionSweep.FRESH_PREFIX, attrs);
        } catch (IOException tmpUnusable) {
            IOException failure = new IOException("native extraction directory " + rejected
                    + " is not usable (" + notPrivate.getMessage() + ") and no fallback directory could be"
                    + " created in java.io.tmpdir (" + tmpUnusable + "). Point -D" + NATIVE_DIR_PROPERTY
                    + " at a writable directory owned by this user.", tmpUnusable);
            failure.addSuppressed(notPrivate);
            throw failure;
        }
    }
}
