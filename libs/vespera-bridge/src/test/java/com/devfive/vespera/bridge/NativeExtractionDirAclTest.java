package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assumptions.assumeTrue;

import com.devfive.vespera.bridge.CurrentUser.WindowsAccount;
import com.devfive.vespera.bridge.NativeExtractionDir.ExtractionDir;
import java.io.IOException;
import java.nio.file.FileSystemException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.attribute.AclEntry;
import java.nio.file.attribute.AclEntryFlag;
import java.nio.file.attribute.AclEntryPermission;
import java.nio.file.attribute.AclEntryType;
import java.nio.file.attribute.AclFileAttributeView;
import java.nio.file.attribute.FileAttribute;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.UserPrincipal;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.List;
import java.util.Set;
import java.util.function.Supplier;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledOnOs;
import org.junit.jupiter.api.condition.OS;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Who may own and write to an extraction directory on Windows: this account
 * and the operating system's own administrators, whatever they are called and
 * whichever of them created it; nobody else.
 */
class NativeExtractionDirAclTest {

    private record Principal(String getName) implements UserPrincipal {}

    private static final UserPrincipal ME = new Principal("HOST\\me");
    private static final UserPrincipal SYSTEM = new Principal("NT AUTHORITY\\SYSTEM");
    private static final UserPrincipal ADMINS = new Principal("BUILTIN\\Administrators");
    private static final UserPrincipal USERS = new Principal("BUILTIN\\Users");
    /** An account Windows cannot resolve to a name any more. */
    private static final UserPrincipal GONE = new Principal("S-1-5-21-1-2-3-1001");

    private static AclEntry allow(UserPrincipal who, Set<AclEntryFlag> flags, AclEntryPermission... rights) {
        return AclEntry.newBuilder().setType(AclEntryType.ALLOW).setPrincipal(who).setFlags(flags)
                .setPermissions(rights).build();
    }

    private static AclEntry full(UserPrincipal who) {
        return allow(who, Set.of(AclEntryFlag.FILE_INHERIT, AclEntryFlag.DIRECTORY_INHERIT),
                EnumSet.allOf(AclEntryPermission.class).toArray(AclEntryPermission[]::new));
    }

    private static List<AclEntry> aclOf(Path path) throws IOException {
        return Files.getFileAttributeView(path, AclFileAttributeView.class).getAcl();
    }

    @AfterEach
    void realIdentity() {
        CurrentUser.sources = CurrentUser.SYSTEM;
        CurrentUser.resetCache();
    }

    /**
     * The files of an elevated process belong to the Administrators group and
     * those of a service to SYSTEM, and only an administrator can hand a file
     * to either: both are as good as the account's own. Another account's
     * file is not.
     */
    @Test
    void anAccountOwnsWhatItsAdministratorsOwnAndNothingOfOtherUsers() {
        WindowsAccount me = new WindowsAccount("HOST\\me");
        assertTrue(CurrentUser.owns(me, ME));
        assertTrue(CurrentUser.owns(me, ADMINS), "created by an elevated process");
        assertTrue(CurrentUser.owns(me, SYSTEM), "created by a service");
        assertFalse(CurrentUser.owns(me, new Principal("HOST\\mallory")));
        assertFalse(CurrentUser.owns(me, new Principal("DOMAIN\\me")), "an account of the same name elsewhere");
        assertFalse(CurrentUser.owns(me, GONE), "an account that is gone");
        assertTrue(CurrentUser.owns(new WindowsAccount(GONE.getName()), GONE),
                "the domain controller is out of reach: the raw SID on both sides");

        assertTrue(CurrentUser.owns(ME, ME));
        assertFalse(CurrentUser.owns(ME, ADMINS), "POSIX: equality only");
    }

    /**
     * A localised Windows calls its administrators something else. They are
     * recognised as the principals that may write to the Windows directory.
     */
    @Test
    void theAdministratorsOfALocalisedWindowsAreTheWritersOfItsSystemDirectory() {
        UserPrincipal system = new Principal("NT-AUTORITÄT\\SYSTEM");
        UserPrincipal admins = new Principal("VORDEFINIERT\\Administratoren");
        UserPrincipal installer = new Principal("NT SERVICE\\TrustedInstaller");
        assertEquals(Set.of(installer, system, admins), NativeExtractionDir.writers(List.of(
                full(installer),
                allow(system, Set.of(), AclEntryPermission.WRITE_DATA, AclEntryPermission.DELETE),
                allow(admins, Set.of(), AclEntryPermission.APPEND_DATA),
                allow(new Principal("VORDEFINIERT\\Benutzer"), Set.of(),
                        AclEntryPermission.READ_DATA, AclEntryPermission.EXECUTE),
                allow(new Principal("ERSTELLER-BESITZER"), Set.of(AclEntryFlag.INHERIT_ONLY),
                        AclEntryPermission.WRITE_DATA))));
    }

    @Test
    void theParentIsConsultedOnlyForAnUnresolvedAccountThatMayWrite() {
        int[] reads = {0};
        Supplier<List<AclEntry>> parent = () -> {
            reads[0]++;
            return List.of(full(GONE));
        };
        assertNull(NativeExtractionDir.aclProblem(List.of(full(ME),
                allow(USERS, Set.of(), AclEntryPermission.READ_DATA),
                allow(GONE, Set.of(), AclEntryPermission.READ_DATA)), ME::equals, parent));
        assertEquals(0, reads[0], "nobody unresolved may write: the parent does not matter");
        assertNull(NativeExtractionDir.aclProblem(List.of(full(ME), full(GONE)), ME::equals, parent),
                "inherited from the parent");
        assertEquals(1, reads[0]);
    }

    /**
     * {@code OWNER RIGHTS} stands for the owner, who has been checked: Python
     * creates its 0700 directories ({@code tempfile.mkdtemp}) with it instead
     * of an entry for the account.
     */
    @Test
    void ownerRightsAreTheCheckedOwnersOwn() {
        assertNull(NativeExtractionDir.aclProblem(
                List.of(full(ME), full(new Principal("\\OWNER RIGHTS"))), ME::equals, List::of));
    }

    /** Every sweep decides by {@link CurrentUser#owns}: the account is known by name, not as a file's owner. */
    @Test
    void theSweepsTakeTheFilesOfTheAccountAndNobodyElses() throws Exception {
        Path base = Files.createTempDirectory("vespera-sweep-owner-");
        try {
            WindowsAccount me = new WindowsAccount(Files.getOwner(base).getName());
            UserPrincipal mallory = new Principal("HOST\\mallory");
            long now = System.currentTimeMillis();
            FileTime old = FileTime.fromMillis(now - VesperaNativeLoader.LEGACY_MIN_AGE_MILLIS - 1000);

            Path fresh = Files.createDirectory(base.resolve(NativeExtractionSweep.FRESH_PREFIX + "1"));
            Path copy = Files.writeString(fresh.resolve("demo.dll"), "x");
            Files.setLastModifiedTime(copy, old);
            Files.setLastModifiedTime(fresh, old);
            assertFalse(NativeExtractionSweep.ownedOldRegularFile(copy, mallory, now));
            assertTrue(NativeExtractionSweep.ownedOldRegularFile(copy, me, now));
            assertFalse(NativeExtractionSweep.removeByPath(fresh, mallory, now));
            assertTrue(NativeExtractionSweep.removeByPath(fresh, me, now));
            assertTrue(Files.notExists(fresh));

            Path cached = Files.createDirectory(base.resolve("vespera-native-0123456789abcdef"));
            Files.setLastModifiedTime(Files.writeString(cached.resolve("demo.dll"), "x"), old);
            Files.setLastModifiedTime(cached, old);
            assertFalse(NativeCacheSweep.removeIfUnused(cached, now, mallory, 1000));
            assertTrue(NativeCacheSweep.removeIfUnused(cached, now, me, 1000));
            assertTrue(Files.notExists(cached));
        } finally {
            LoaderTestSupport.deleteTree(base);
        }
    }

    /**
     * The identity is the account of the process's access token. The
     * {@code user.name} property is only an environment variable: a launcher
     * overrides it, a service run as SYSTEM gets the machine's name in it, and
     * an account named like its computer resolves to the computer.
     */
    @Test
    @EnabledOnOs(OS.WINDOWS)
    void theAccountIsTheOneOfTheProcessTokenWhateverUserNameSays() throws Exception {
        String saved = System.getProperty("user.name");
        Path probe = Files.createTempFile("vespera-owner-", ".probe");
        try {
            for (String name : new String[] {"vespera-no-such-user", System.getenv("COMPUTERNAME") + "$",
                    System.getenv("COMPUTERNAME"), "?", ""}) {
                System.setProperty("user.name", name);
                CurrentUser.resetCache();
                assertTrue(CurrentUser.owns(CurrentUser.of(), Files.getOwner(probe)), "user.name=" + name);
            }
        } finally {
            System.setProperty("user.name", saved);
            Files.delete(probe);
        }
    }

    @Test
    @EnabledOnOs(OS.WINDOWS)
    void theInstallerServiceIsTrustedLikeTheAdministrators() throws Exception {
        UserPrincipal installer = Path.of("").getFileSystem().getUserPrincipalLookupService()
                .lookupPrincipalByName("NT SERVICE\\TrustedInstaller");
        assertTrue(NativeExtractionDir.osTrusted(installer), "every directory under C:\\Program Files names it");
        assertFalse(NativeExtractionDir.osTrusted(new Principal("HOST\\mallory")));
        assertFalse(NativeExtractionDir.osTrusted(GONE));
    }

    /**
     * {@code C:\Windows\Temp}, where services keep their temp files: every
     * user may add files to a directory created there. The loader's own
     * directories do not inherit that, so they are reused instead of being
     * refused, and replaced by one more fresh copy, on every start.
     */
    @Test
    @EnabledOnOs(OS.WINDOWS)
    void theLoadersOwnDirectoriesArePrivateWhateverTheParentHandsDown() throws Exception {
        Path shared = Files.createTempDirectory("vespera-shared-tmp-");
        try {
            letUsersAddFiles(shared);
            Path base = shared.resolve("vespera-me");
            ExtractionDir first = NativeExtractionDir.prepareDir(base, "vespera-native-abc");
            assertTrue(first.reusable(), "created private");
            assertEquals(base.toRealPath().resolve("vespera-native-abc"), first.dir());
            Path library = Files.writeString(first.dir().resolve("demo.dll"), "x");
            for (Path own : List.of(base, first.dir(), library)) {
                assertOnlyOursMayWrite(own);
            }
            assertTrue(NativeExtractionDir.prepareDir(base, "vespera-native-abc").reusable(), "and reused");
        } finally {
            LoaderTestSupport.deleteTree(shared);
        }
    }

    /**
     * A temp directory moved to another drive, with a junction ({@code /J}) or
     * a symbolic link ({@code /D}) left behind: created and reused through it.
     */
    @ParameterizedTest
    @ValueSource(strings = {"/J", "/D"})
    @EnabledOnOs(OS.WINDOWS)
    void aDirectoryBelowALinkIsCreatedAndReused(String kind) throws Exception {
        Path root = Files.createTempDirectory("vespera-linked-");
        Path link = root.resolve("temp");
        try {
            Path target = Files.createDirectory(root.resolve("moved"));
            int made = new ProcessBuilder("cmd", "/c", "mklink", kind, link.toString(), target.toString())
                    .redirectErrorStream(true).redirectOutput(root.resolve("mklink.out").toFile())
                    .start().waitFor();
            assumeTrue(made == 0, "symbolic links need a privilege");
            for (int start = 0; start < 2; start++) {
                ExtractionDir dir = NativeExtractionDir.prepareDir(link.resolve("vespera-me"), "vespera-native-abc");
                assertTrue(dir.reusable());
                assertEquals(target.toRealPath().resolve("vespera-me").resolve("vespera-native-abc"), dir.dir());
            }
        } finally {
            Files.deleteIfExists(link);
            LoaderTestSupport.deleteTree(root);
        }
    }

    /**
     * A refused directory is replaced by one of this JVM's own, for which
     * the same holds: nobody else can plant a file in it.
     */
    @Test
    @EnabledOnOs(OS.WINDOWS)
    void theFallbackDirectoryIsPrivateToo() throws Exception {
        Path base = Files.createTempDirectory("vespera-open-base-");
        try {
            letUsersAddFiles(base);
            List<ExtractionDir> fresh = new ArrayList<>();
            List<String> warnings = LoaderTestSupport.warningsDuring(
                    () -> fresh.add(NativeExtractionDir.prepareDir(base, "vespera-native-abc")));
            assertFalse(fresh.get(0).reusable());
            assertEquals(1, warnings.size(), warnings.toString());
            assertTrue(warnings.get(0).contains(fresh.get(0).dir().toString()), warnings.get(0));
            assertOnlyOursMayWrite(fresh.get(0).dir());
            Files.delete(fresh.get(0).dir());
        } finally {
            LoaderTestSupport.deleteTree(base);
        }
    }

    private static void assertOnlyOursMayWrite(Path own) throws IOException {
        List<AclEntry> acl = aclOf(own);
        assertFalse(acl.isEmpty());
        assertTrue(acl.stream().allMatch(
                entry -> CurrentUser.owns(new WindowsAccount(accountName()), entry.principal())), own + ": " + acl);
    }

    /** A file share or a FAT volume may refuse a directory that comes with an ACL: it is verified like any other. */
    @Test
    @EnabledOnOs(OS.WINDOWS)
    void aFileSystemThatTakesNoAclStillGetsItsDirectories() throws Exception {
        Path root = Files.createTempDirectory("vespera-no-acl-").toRealPath();
        try {
            // Private already, so what is created without an ACL of its own is, too.
            Path parent = NativeExtractionDir.prepareDir(root, "vespera-native-abc").dir();
            CountingFileSystem noAcls = new CountingFileSystem() {
                @Override
                public void createDirectory(Path dir, FileAttribute<?>... attrs) throws IOException {
                    if (attrs.length > 0) {
                        throw new FileSystemException(dir.toString(), null, "The request is not supported");
                    }
                    super.createDirectory(dir);
                }
            };
            ExtractionDir created = NativeExtractionDir.prepareDir(
                    noAcls.path(parent).resolve("vespera-me"), "vespera-native-abc");
            assertTrue(created.reusable());
            assertTrue(Files.isDirectory(parent.resolve("vespera-me").resolve("vespera-native-abc")));
        } finally {
            LoaderTestSupport.deleteTree(root);
        }
    }

    /** Everybody who can log on may add files to {@code dir} and to what is created in it. */
    private static UserPrincipal letUsersAddFiles(Path dir) throws IOException {
        // "Users" in this Windows' language: may read its system directory, not write to it.
        List<AclEntry> windows = aclOf(Path.of(System.getenv("SystemRoot")));
        Set<UserPrincipal> administrators = NativeExtractionDir.writers(windows);
        UserPrincipal users = windows.stream()
                .filter(entry -> !entry.flags().contains(AclEntryFlag.INHERIT_ONLY))
                .map(AclEntry::principal)
                .filter(who -> !administrators.contains(who) && !NativeExtractionDir.isCapabilitySid(who))
                .findFirst().orElseThrow();
        List<AclEntry> acl = new ArrayList<>(aclOf(dir));
        acl.add(allow(users, Set.of(AclEntryFlag.DIRECTORY_INHERIT, AclEntryFlag.FILE_INHERIT),
                AclEntryPermission.WRITE_DATA, AclEntryPermission.APPEND_DATA));
        Files.getFileAttributeView(dir, AclFileAttributeView.class).setAcl(acl);
        return users;
    }

    private static String accountName() {
        try {
            return CurrentUser.of().getName();
        } catch (IOException unknown) {
            throw new AssertionError(unknown);
        }
    }

    @Test
    @EnabledOnOs(OS.WINDOWS)
    void aDirectoryOthersMayWriteToIsRefused() throws Exception {
        Path dir = Files.createTempDirectory("vespera-open-");
        try {
            UserPrincipal users = letUsersAddFiles(dir);
            List<AclEntry> parent = aclOf(dir.getParent());
            String refused = assertThrows(NativeExtractionDir.UnsafeDirectoryException.class,
                    () -> NativeExtractionDir.requireOwnedAclDirectory(dir, () -> parent)).getMessage();
            assertTrue(refused.contains(users.getName() + " is granted "), refused);
        } finally {
            Files.delete(dir);
        }
    }

    @Test
    @EnabledOnOs(OS.WINDOWS)
    void aDirectoryOfAnotherAccountIsRefused() throws Exception {
        Path dir = Files.createTempDirectory("vespera-foreign-");
        try {
            UserPrincipal owner = Files.getOwner(dir);
            CurrentUser.sources = new CurrentUser.Sources() {
                @Override
                public UserPrincipal processOwner() {
                    return new Principal("HOST\\mallory");
                }

                @Override
                public UserPrincipal tmpdirProbeOwner() {
                    return null;
                }

                @Override
                public UserPrincipal userNameLookup() {
                    return null;
                }
            };
            CurrentUser.resetCache();
            String refused = assertThrows(NativeExtractionDir.UnsafeDirectoryException.class,
                    () -> NativeExtractionDir.requireOwnedAclDirectory(dir, List::of)).getMessage();
            assertEquals(dir + " is owned by " + owner.getName() + ", not HOST\\mallory", refused);
        } finally {
            Files.delete(dir);
        }
    }
}
