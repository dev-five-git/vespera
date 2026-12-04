package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.attribute.AclEntry;
import java.nio.file.attribute.AclEntryPermission;
import java.nio.file.attribute.AclEntryType;
import java.nio.file.attribute.AclFileAttributeView;
import java.nio.file.attribute.PosixFilePermissions;
import java.nio.file.attribute.UserPrincipal;
import java.util.Base64;
import java.util.EnumSet;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/**
 * The current-user answer behind the extraction-directory ownership checks
 * must not come from the directory being verified while a trusted source is
 * available, and an answer that did come from it must never be cached.
 */
class CurrentUserTest {

    private static final UserPrincipal MALLORY = () -> "mallory";

    /** A scripted {@link CurrentUser.Sources}; {@code null} answers mean "unavailable". */
    private static class Scripted implements CurrentUser.Sources {
        UserPrincipal process;
        UserPrincipal tmpdir;
        UserPrincipal userName;
        final AtomicInteger trustedCalls = new AtomicInteger();

        @Override
        public UserPrincipal processOwner() {
            trustedCalls.incrementAndGet();
            return process;
        }

        @Override
        public UserPrincipal tmpdirProbeOwner() throws IOException {
            if (tmpdir == null) {
                throw new IOException("java.io.tmpdir is read-only");
            }
            return tmpdir;
        }

        @Override
        public UserPrincipal userNameLookup() throws IOException {
            if (userName == null) {
                throw new UnsupportedOperationException("no principal lookup");
            }
            return userName;
        }
    }

    private Path dir;

    @BeforeEach
    void setUp() throws IOException {
        CurrentUser.resetCache();
        dir = Files.createTempDirectory("vespera-current-user-");
        if (posix()) {
            Files.setPosixFilePermissions(dir, PosixFilePermissions.fromString("rwx------"));
        }
    }

    @AfterEach
    void tearDown() throws IOException {
        CurrentUser.sources = CurrentUser.SYSTEM;
        CurrentUser.resetCache();
        if (posix() && Files.exists(dir)) {
            Files.setPosixFilePermissions(dir, PosixFilePermissions.fromString("rwx------"));
        }
        Files.deleteIfExists(dir);
    }

    private static boolean posix() {
        return FileSystems.getDefault().supportedFileAttributeViews().contains("posix");
    }

    private static Scripted install(Scripted scripted) {
        CurrentUser.sources = scripted;
        return scripted;
    }

    @Test
    void processOwnerWinsAndIsCachedWithoutProbingTheDirectory() throws Exception {
        UserPrincipal me = () -> "me";
        Scripted s = install(new Scripted());
        s.process = me;
        assertSame(me, CurrentUser.of());
        assertSame(me, CurrentUser.of());
        assertEquals(1, s.trustedCalls.get(), "cached after the first answer");
    }

    @Test
    void tmpdirProbeThenUserNameLookupPrecedeTheDirectory() throws Exception {
        UserPrincipal me = () -> "me";
        Scripted s = install(new Scripted());
        s.tmpdir = me;
        assertSame(me, CurrentUser.of());

        CurrentUser.resetCache();
        Scripted lookup = install(new Scripted());
        lookup.userName = me;
        assertSame(me, CurrentUser.of());
    }

    @Test
    void anUntrustedTmpdirFallsThroughToTheUserNameLookupNotTheDirectory() throws Exception {
        UserPrincipal me = () -> "me";
        // tmpdirProbeOwner answers null for an untrusted java.io.tmpdir.
        Scripted s = install(new Scripted() {
            @Override
            public UserPrincipal tmpdirProbeOwner() {
                return null;
            }
        });
        s.userName = me;
        assertSame(me, CurrentUser.of());
    }

    /**
     * No trusted source (no procfs owner, no usable temp directory, no
     * resolvable {@code user.name}): the lookup fails closed and never probes
     * the directory being verified, so the loader cannot accept a directory
     * on an answer that directory supplied.
     */
    @Test
    void withoutATrustedSourceTheLookupFailsClosedWithTheDirectoryAdvice() {
        install(new Scripted());
        IOException e = assertThrows(IOException.class, CurrentUser::of);
        assertTrue(e.getMessage().contains("-Dvespera.native.dir"), e.getMessage());
        assertThrows(IOException.class, CurrentUser::of, "a failed answer is not cached");
    }

    @Test
    void anOwnershipCheckFailsClosedWithoutATrustedSource() {
        assumeTrue(posix(), "POSIX file permissions required");
        install(new Scripted());
        assertThrows(IOException.class, () -> VesperaNativeLoader.requirePrivateDirectory(dir),
                "the directory being verified is not accepted on its own answer");
    }

    /**
     * The round-9 scenario: the directory being verified answers the probe
     * with an attacker-owned file. With a trusted source available the
     * ownership check never sees that answer.
     */
    @Test
    void anAttackerOwnedProbeCannotVouchForTheDirectory() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        UserPrincipal owner = Files.getOwner(dir, LinkOption.NOFOLLOW_LINKS);
        Scripted s = install(new Scripted());
        s.process = owner;
        VesperaNativeLoader.requirePrivateDirectory(dir);

        CurrentUser.resetCache();
        Scripted attacked = install(new Scripted());
        attacked.process = MALLORY;
        assertThrows(VesperaNativeLoader.UnsafeDirectoryException.class,
                () -> VesperaNativeLoader.requirePrivateDirectory(dir),
                "a directory not owned by the trusted current user is rejected");
    }

    @Test
    void groupWritableDirectoryIsRejectedBeforeTheCurrentUserIsWorkedOut() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Files.setPosixFilePermissions(dir, PosixFilePermissions.fromString("rwxrwx---"));
        Scripted s = install(new Scripted());
        assertThrows(VesperaNativeLoader.UnsafeDirectoryException.class,
                () -> VesperaNativeLoader.requirePrivateDirectory(dir));
        assertEquals(0, s.trustedCalls.get());
    }

    @Test
    void systemSourcesAgreeWithTheOwnerOfAFileThisProcessCreates() throws Exception {
        Path probe = Files.createTempFile(dir, "owner-", ".probe");
        UserPrincipal fileOwner;
        try {
            fileOwner = Files.getOwner(probe, LinkOption.NOFOLLOW_LINKS);
        } finally {
            Files.delete(probe);
        }
        UserPrincipal process = CurrentUser.SYSTEM.processOwner();
        if (System.getProperty("os.name", "").toLowerCase(Locale.ROOT).startsWith("linux")) {
            assertEquals(fileOwner, process);
        } else {
            assertNull(process);
        }
        // The probe answers only when java.io.tmpdir passes the trust check. A temp directory
        // another principal can write to (on Windows, an explicit stale SID in its ACL, as
        // some machines carry) is refused, and the user-name lookup answers instead.
        // The trust check is made against the identity the production probe derives the same way
        // (the process owner, else the user-name lookup): the two can differ off Linux.
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        UserPrincipal self = CurrentUser.SYSTEM.processOwner();
        if (self == null) {
            self = CurrentUser.SYSTEM.userNameLookup();
        }
        UserPrincipal probeOwner = CurrentUser.SYSTEM.tmpdirProbeOwner();
        boolean tmpdirTrusted = CurrentUser.trustedTmpdir(tmp, self);
        if (tmpdirTrusted) {
            // The probe is owned like any file this process creates under the temp directory. That
            // can differ from the process identity (on Windows an elevated token's default owner
            // is BUILTIN\Administrators), so compare it with fileOwner, not self.
            assertEquals(fileOwner, probeOwner);
        } else {
            assertNull(probeOwner);
        }
        CurrentUser.resetCache();
        // The identity the production chain derives on this path: the process owner when known
        // (Linux), else the probe owner when java.io.tmpdir is trusted, else the user-name lookup.
        // Only the trusted probe is the file owner; an untrusted temp dir answers the user-name
        // lookup, which can differ from fileOwner (an elevated Windows token).
        UserPrincipal expected = process != null ? process
                : tmpdirTrusted ? fileOwner : CurrentUser.SYSTEM.userNameLookup();
        assertEquals(expected, VesperaNativeLoader.currentUser());
    }

    @Test
    void aTmpdirAnotherUserOwnsIsNotTrustedEvenWhenNoOneElseCanWriteIt() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path owned = Files.createTempDirectory(dir, "owned-");
        try {
            Files.setPosixFilePermissions(owned, PosixFilePermissions.fromString("rwxr-xr-x"));
            UserPrincipal owner = Files.getOwner(owned);
            // Owned by this process: trusted.
            assertTrue(CurrentUser.trustedTmpdir(owned, owner));
            // Owned by mallory at 0755: the owner can rename the probe before it is read.
            assertFalse(CurrentUser.trustedTmpdir(owned, MALLORY));
            // The process identity is unknown: nothing can be verified.
            assertFalse(CurrentUser.trustedTmpdir(owned, null));
        } finally {
            Files.deleteIfExists(owned);
        }
    }

    /**
     * The Everyone group, located by its well-known SID (S-1-1-0) and not by a name:
     * the account name is localized (e.g. a Korean Windows shows it in Korean), so
     * PowerShell translates the SID to the local name, base64-encoded so the output
     * is plain ASCII whatever the console codepage, and the name is then looked up.
     * {@code lookupPrincipalByName} does not take SID strings, hence the translation.
     */
    private static UserPrincipal everyonePrincipal() throws IOException, InterruptedException {
        Process translate = new ProcessBuilder("powershell.exe", "-NoProfile", "-NonInteractive",
                "-Command",
                "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("
                        + "(New-Object Security.Principal.SecurityIdentifier 'S-1-1-0')"
                        + ".Translate([Security.Principal.NTAccount]).Value))")
                .start();
        String encoded = new String(translate.getInputStream().readAllBytes(),
                StandardCharsets.US_ASCII).trim();
        assertEquals(0, translate.waitFor(), "PowerShell could not translate S-1-1-0");
        String name = new String(Base64.getDecoder().decode(encoded), StandardCharsets.UTF_8);
        return FileSystems.getDefault().getUserPrincipalLookupService().lookupPrincipalByName(name);
    }

    @Test
    void aNonPosixTmpdirIsTrustedOnlyWhileItsAclKeepsOtherUsersOut() throws Exception {
        assumeTrue(System.getProperty("os.name", "").toLowerCase(Locale.ROOT).startsWith("windows"),
                "Windows ACL required");
        Path tmp = Files.createTempDirectory(dir, "acl-");
        try {
            UserPrincipal me = Files.getOwner(tmp);
            AclFileAttributeView view = Files.getFileAttributeView(tmp, AclFileAttributeView.class);
            AclEntry mine = AclEntry.newBuilder()
                    .setType(AclEntryType.ALLOW)
                    .setPrincipal(me)
                    .setPermissions(EnumSet.allOf(AclEntryPermission.class))
                    .build();
            view.setAcl(List.of(mine));
            assertTrue(CurrentUser.trustedTmpdir(tmp, me), "owned, and only the owner can write");
            // Everyone may add files here: another user could plant or swap the probe.
            UserPrincipal everyone = everyonePrincipal();
            assertNotNull(everyone, "the Everyone group must resolve on a Windows test host");
            AclEntry open = AclEntry.newBuilder()
                    .setType(AclEntryType.ALLOW)
                    .setPrincipal(everyone)
                    .setPermissions(EnumSet.of(AclEntryPermission.WRITE_DATA))
                    .build();
            view.setAcl(List.of(mine, open));
            assertFalse(CurrentUser.trustedTmpdir(tmp, me), "a write grant to Everyone is refused");
            assertFalse(CurrentUser.trustedTmpdir(tmp, MALLORY), "a directory another user owns is refused");
        } finally {
            Files.deleteIfExists(tmp);
        }
    }

    @Test
    void aWorldWritableNonStickyTmpdirIsNotProbed() throws Exception {
        assumeTrue(posix(), "POSIX file permissions required");
        Path shared = Files.createTempDirectory(dir, "shared-");
        Files.setPosixFilePermissions(shared, PosixFilePermissions.fromString("rwxrwxrwx"));
        String saved = System.getProperty("java.io.tmpdir");
        try {
            System.setProperty("java.io.tmpdir", shared.toString());
            // Another local user could replace the probe here: no probe owner is trusted.
            assertNull(CurrentUser.SYSTEM.tmpdirProbeOwner());
            try (var listing = Files.list(shared)) {
                assertEquals(0, listing.count(), "no probe was created in the shared directory");
            }
        } finally {
            System.setProperty("java.io.tmpdir", saved);
            Files.deleteIfExists(shared);
        }
    }

    @Test
    void userNameLookupIgnoresUnknownAndPlaceholderNames() throws Exception {
        String saved = System.getProperty("user.name");
        try {
            System.setProperty("user.name", "?");
            assertNull(CurrentUser.SYSTEM.userNameLookup());
            System.setProperty("user.name", " ");
            assertNull(CurrentUser.SYSTEM.userNameLookup());
            System.setProperty("user.name", "vespera-no-such-user-" + System.nanoTime());
            assertNull(CurrentUser.SYSTEM.userNameLookup());
            System.setProperty("user.name", saved);
            UserPrincipal resolved = CurrentUser.SYSTEM.userNameLookup();
            assertNotNull(resolved);
            // The lookup resolves the requested account. Windows may qualify the name with a
            // domain or host (DOMAIN\\user) and folds case, so compare the account part only.
            String account = resolved.getName().substring(resolved.getName().lastIndexOf('\\') + 1);
            assertTrue(account.equalsIgnoreCase(saved),
                    "resolved " + resolved.getName() + " for user.name " + saved);
        } finally {
            System.setProperty("user.name", saved);
        }
    }
}
