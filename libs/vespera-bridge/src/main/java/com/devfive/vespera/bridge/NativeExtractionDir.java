package com.devfive.vespera.bridge;

import java.io.IOException;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.attribute.AclEntry;
import java.nio.file.attribute.AclEntryFlag;
import java.nio.file.attribute.AclEntryPermission;
import java.nio.file.attribute.AclEntryType;
import java.nio.file.attribute.AclFileAttributeView;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileAttribute;
import java.nio.file.attribute.PosixFileAttributes;
import java.nio.file.attribute.PosixFilePermission;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * The directory a bundled native library is extracted into, and the checks
 * that make a cached copy in it trustworthy: private to the current user on
 * POSIX (mode, owner, ancestors) and by owner + ACL elsewhere (Windows). Split
 * out of {@link VesperaNativeLoader}, whose class documentation describes the
 * rules; a directory that fails them is replaced by a fresh temp directory
 * for this JVM only.
 */
final class NativeExtractionDir {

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
            privateDirectory(baseDir);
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
            privateDirectory(dir);
            return new ExtractionDir(dir, true);
        } catch (IOException | SecurityException notPrivate) {
            Path fresh = freshTempDir(baseDir.resolve(hashDirName), notPrivate, withMode(OWNER_ONLY));
            fresh.toFile().deleteOnExit();
            BridgeLog.LOG.log(System.Logger.Level.WARNING, "vespera: native extraction directory "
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
     * owned by the current user or one of the system's administrators
     * ({@link CurrentUser#owns}), and their ACL must not grant write-like
     * rights to anyone else (see {@link #aclProblem} for the unresolved-SID
     * rule: an inherited stale grant does not count).  Otherwise — e.g. a directory another user
     * created first under a shared {@code java.io.tmpdir} to plant a DLL — the
     * library goes into a fresh, randomly named temp directory for this JVM
     * only. A directory the loader creates itself is private from the start
     * ({@link #privateAcl}, the counterpart of mode {@code 0700}).
     */
    static ExtractionDir prepareAclDir(Path baseDir, String hashDirName) throws IOException {
        Path dir = baseDir.resolve(hashDirName);
        try {
            List<AclEntry> baseAcl = ownedAclDirectory(baseDir, null);
            // As on POSIX: extract and load through the path that was checked.
            dir = baseDir.toRealPath().resolve(hashDirName);
            ownedAclDirectory(dir, baseAcl);
            return new ExtractionDir(dir, true);
        } catch (IOException | SecurityException | UnsupportedOperationException notPrivate) {
            Path fresh = freshTempDir(dir, notPrivate, privateAcl());
            fresh.toFile().deleteOnExit();
            BridgeLog.LOG.log(System.Logger.Level.WARNING, "vespera: native extraction directory " + dir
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

    /** The ACL of {@code dir}, verified by {@link #requireOwnedAclDirectory}; created first when it does not exist. */
    private static List<AclEntry> ownedAclDirectory(Path dir, List<AclEntry> parentAcl) throws IOException {
        try {
            return requireOwnedAclDirectory(dir, parentAcl);
        } catch (NoSuchFileException firstStart) {
            try {
                createDirectory(dir, privateAcl());
            } catch (IOException | UnsupportedOperationException noAcl) {
                createDirectory(dir, new FileAttribute<?>[0]); // a file system that takes none
            }
            return requireOwnedAclDirectory(dir, parentAcl);
        }
    }

    /**
     * The ACL of a directory the loader creates: full control for this account
     * and the system's administrators, instead of whatever the parent hands
     * down ({@code C:\Windows\Temp}, where services run, lets every user add
     * files to a new directory). No attribute, that is the inherited ACL
     * (verified like any other), when an account cannot be resolved.
     */
    private static FileAttribute<?>[] privateAcl() {
        Set<UserPrincipal> full = new LinkedHashSet<>();
        try {
            full.add(FileSystems.getDefault().getUserPrincipalLookupService()
                    .lookupPrincipalByName(currentUser().getName()));
        } catch (IOException | RuntimeException unresolvable) {
            return new FileAttribute<?>[0];
        }
        for (UserPrincipal admin : SystemWriters.ALL) {
            // By their English names SYSTEM and Administrators, the only ones older versions accept.
            if (isWellKnownAdmin(admin)) {
                full.add(admin);
            }
        }
        if (full.size() == 1) {
            full.addAll(SystemWriters.ALL); // a localised Windows
        }
        if (full.size() == 1) {
            return new FileAttribute<?>[0];
        }
        List<AclEntry> acl = new ArrayList<>();
        for (UserPrincipal principal : full) {
            acl.add(AclEntry.newBuilder().setType(AclEntryType.ALLOW).setPrincipal(principal)
                    .setFlags(AclEntryFlag.FILE_INHERIT, AclEntryFlag.DIRECTORY_INHERIT)
                    .setPermissions(EnumSet.allOf(AclEntryPermission.class)).build());
        }
        return new FileAttribute<?>[] {new AclAttribute(acl)};
    }

    /** The {@code acl:acl} attribute of a new directory. */
    private record AclAttribute(List<AclEntry> value) implements FileAttribute<List<AclEntry>> {
        @Override
        public String name() {
            return "acl:acl";
        }
    }

    /**
     * Require {@code dir} to be a real directory whose owner and every
     * principal with write-like rights are this account or the system's
     * administrators. Returns its ACL.
     *
     * @param parentAcl the ACL of its parent, {@code null} when not read yet
     */
    static List<AclEntry> requireOwnedAclDirectory(Path dir, List<AclEntry> parentAcl) throws IOException {
        BasicFileAttributes attrs =
                Files.readAttributes(dir, BasicFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        if (attrs.isSymbolicLink() || attrs.isOther() || !attrs.isDirectory()) {
            throw new UnsafeDirectoryException(dir + " is a link/junction or not a directory");
        }
        UserPrincipal owner = Files.getOwner(dir, LinkOption.NOFOLLOW_LINKS);
        UserPrincipal me = currentUser();
        if (!CurrentUser.owns(me, owner)) {
            throw new UnsafeDirectoryException(
                    dir + " is owned by " + owner.getName() + ", not " + me.getName());
        }
        AclFileAttributeView view =
                Files.getFileAttributeView(dir, AclFileAttributeView.class, LinkOption.NOFOLLOW_LINKS);
        if (view == null) {
            throw new UnsafeDirectoryException(dir + " has no ACL to verify");
        }
        List<AclEntry> acl = view.getAcl();
        String problem = aclProblem(acl, me, dir, parentAcl);
        if (problem != null) {
            throw new UnsafeDirectoryException(dir + ": " + problem);
        }
        return acl;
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
     * Why {@code acl} lets somebody other than {@code me} and the system's
     * administrators ({@link CurrentUser#owns}) write into {@code dir},
     * or {@code null}.  Inherit-only entries (which only apply to new
     * children, e.g. {@code CREATOR OWNER}), {@code DENY} entries,
     * {@code OWNER RIGHTS} (the owner, who is checked separately) and
     * app-container / capability SIDs ({@link #isCapabilitySid}, {@code S-1-15-...},
     * no user can log on as them) are ignored.
     *
     * <p>A principal Windows cannot resolve to a name (a raw {@code S-1-...}
     * SID, e.g. a domain account that is unreachable right now) is untrusted
     * like a named one when its write-like rights are explicit on this
     * directory. When the same grant is inherited from {@code parentAcl} (a
     * stale SID on {@code %TEMP%} that every new child directory picks up;
     * {@code null}: read from the parent of {@code dir} for such an entry) it is
     * not: that is the normal state of many domain-joined machines, and
     * refusing it would fall back to a fresh copy on every start.
     */
    static String aclProblem(List<AclEntry> acl, UserPrincipal me, Path dir, List<AclEntry> parentAcl) {
        for (AclEntry entry : acl) {
            AclEntryPermission granted = writeLike(entry);
            UserPrincipal who = entry.principal();
            if (granted == null || isCapabilitySid(who) || OWNER_RIGHTS.equals(who.getName())
                    || CurrentUser.owns(me, who)) {
                continue;
            }
            if (isUnresolvedSid(who)) {
                if (parentAcl == null) {
                    parentAcl = parentAcl(dir);
                }
                if (inheritedFrom(entry, parentAcl)) {
                    continue;
                }
            }
            return who.getName() + " is granted " + granted;
        }
        return null;
    }

    /** A write-like right {@code entry} grants on the object itself, or {@code null}. */
    private static AclEntryPermission writeLike(AclEntry entry) {
        if (entry.type() == AclEntryType.ALLOW && !entry.flags().contains(AclEntryFlag.INHERIT_ONLY)) {
            for (AclEntryPermission permission : entry.permissions()) {
                if (WRITE_LIKE.contains(permission)) {
                    return permission;
                }
            }
        }
        return null;
    }

    /** The principals {@code acl} lets write to its directory. */
    static Set<UserPrincipal> writers(List<AclEntry> acl) {
        Set<UserPrincipal> writers = new LinkedHashSet<>();
        for (AclEntry entry : acl) {
            if (writeLike(entry) != null) {
                writers.add(entry.principal());
            }
        }
        return writers;
    }

    /**
     * Whether {@code principal} administers this machine: {@code SYSTEM},
     * {@code Administrators} or {@code TrustedInstaller}. Their names are
     * localised, so a principal that does not carry one of the two English
     * ones is looked for among those that may write to the Windows directory:
     * whoever can replace the DLLs in there needs no extraction directory to
     * get at this process.
     */
    static boolean osTrusted(UserPrincipal principal) {
        return isWellKnownAdmin(principal)
                || !isUnresolvedSid(principal) && SystemWriters.ALL.contains(principal);
    }

    /** The {@link #writers} of {@code %SystemRoot%}, read once and only when they are needed. */
    private static final class SystemWriters {
        static final Set<UserPrincipal> ALL = read();

        private static Set<UserPrincipal> read() {
            try {
                String windows = System.getenv("SystemRoot");
                return windows == null ? Set.of() : writers(
                        Files.getFileAttributeView(Path.of(windows), AclFileAttributeView.class).getAcl());
            } catch (IOException | RuntimeException unreadable) {
                return Set.of();
            }
        }
    }

    private static final String[] WELL_KNOWN_ADMINS = {"NT AUTHORITY\\SYSTEM", "BUILTIN\\Administrators"};

    /** {@code S-1-3-4} as Windows names it. */
    private static final String OWNER_RIGHTS = "\\OWNER RIGHTS";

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

    /** {@code SYSTEM} / {@code Administrators} by (English) account name: see {@link #osTrusted}. */
    static boolean isWellKnownAdmin(UserPrincipal principal) {
        String name = principal.getName();
        for (String admin : WELL_KNOWN_ADMINS) {
            if (admin.equalsIgnoreCase(name)) {
                return true;
            }
        }
        return false;
    }

    /** {@link #requirePrivateDirectory}, creating {@code dir} first when it does not exist. */
    private static void privateDirectory(Path dir) throws IOException {
        try {
            requirePrivateDirectory(dir);
        } catch (NoSuchFileException firstStart) {
            createDirectory(dir, withMode(OWNER_ONLY), withMode(OWNER_ONLY));
            requirePrivateDirectory(dir);
        }
    }

    private static final String OWNER_ONLY = "rwx------";

    /** POSIX: what a new file or directory is created with to have {@code mode} from the start. */
    static FileAttribute<?>[] withMode(String mode) {
        return new FileAttribute<?>[] {
                PosixFilePermissions.asFileAttribute(PosixFilePermissions.fromString(mode))};
    }

    /** Create {@code dir}, and its missing parents, unless another JVM is faster: the caller verifies either way. */
    private static void createDirectory(Path dir, FileAttribute<?>[] attrs, FileAttribute<?>... parentAttrs)
            throws IOException {
        Path parent = dir.toAbsolutePath().getParent();
        if (parent != null && !Files.exists(parent)) {
            Files.createDirectories(parent, parentAttrs);
        }
        try {
            Files.createDirectory(dir, attrs);
        } catch (FileAlreadyExistsException raced) {
            // Verified like one that was there before.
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
     * POSIX: no other user can swap a component of the
     * {@linkplain Path#toRealPath real path} {@code realBase} (a private directory inside a group-writable
     * {@code /shared/apps} could be renamed away and replaced, and
     * {@code System.load} resolves the path by name). Every ancestor
     * is owned by this user or {@code root} and is not
     * group/other-writable unless it has the sticky bit ({@code /tmp}, where
     * only an entry's owner may rename it — the next component is checked
     * for its owner in turn).
     */
    static void requireSafeAncestors(Path realBase) throws IOException {
        UserPrincipal me = currentUser();
        for (Path dir = realBase.getParent(); dir != null; dir = dir.getParent()) {
            PosixFileAttributes attrs =
                    Files.readAttributes(dir, PosixFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
            String owner = attrs.owner().getName();
            if (!attrs.owner().equals(me) && !"root".equals(owner)) {
                throw new UnsafeDirectoryException(
                        dir + " (an ancestor of " + realBase + ") is owned by " + owner);
            }
            Set<PosixFilePermission> perms = attrs.permissions();
            if ((perms.contains(PosixFilePermission.GROUP_WRITE)
                    || perms.contains(PosixFilePermission.OTHERS_WRITE)) && !sticky(dir)) {
                throw new UnsafeDirectoryException(dir + " (an ancestor of " + realBase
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
            FileAttribute<?>... attrs) throws IOException {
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
