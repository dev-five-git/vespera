package kr.devfive.vespera

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Assumptions.assumeTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.assertThrows
import org.junit.jupiter.params.ParameterizedTest
import org.junit.jupiter.params.provider.CsvSource

class NativePlatformTest {
    @ParameterizedTest
    @CsvSource(
        "Windows 11, windows",
        "Mac OS X, macos",
        // "darwin" contains "win": it must still map to macos.
        "Darwin, macos",
        "Linux, linux",
        "GNU/Linux, linux",
        "FreeBSD, freebsd",
        "SunOS, sunos",
        "AIX, aix",
        "HP-UX, hpux",
        "///, unknown",
    )
    fun detectsTheOsSegment(osName: String, expected: String) {
        assertEquals(expected, NativePlatform.detectOs(osName))
    }

    @ParameterizedTest
    @CsvSource(
        "amd64, x86_64", "x86_64, x86_64", "aarch64, aarch64", "ARM64, aarch64", "riscv64, riscv64",
        // A 32-bit Linux JVM's i386..i686 is the x86 arch (Windows already reports x86).
        "x86, x86", "i386, x86", "i486, x86", "i586, x86", "i686, x86",
    )
    fun detectsTheArchSegment(osArch: String, expected: String) {
        assertEquals(expected, NativePlatform.detectArch(osArch))
    }

    @ParameterizedTest
    @CsvSource(
        "release, , 'cargo build -p demo --release'",
        "dev, , 'cargo build -p demo'",
        "debug, aarch64-unknown-linux-gnu, 'cargo build -p demo --target aarch64-unknown-linux-gnu'",
        "bench, x86_64-pc-windows-msvc, 'cargo build -p demo --profile bench --target x86_64-pc-windows-msvc'",
    )
    fun buildsProfileAndTargetAwareCargoCommands(profile: String, triple: String?, expected: String) {
        assertEquals(expected, NativePlatform.cargoCommand("demo", profile, triple).joinToString(" "))
    }

    /** Cargo's built-in profiles inherit their output directory: `test` → debug, `bench` → release. */
    @ParameterizedTest
    @CsvSource(
        "dev, debug",
        "debug, debug",
        "test, debug",
        "release, release",
        "bench, release",
        "dist, dist",
    )
    fun mapsProfilesToTheirCargoOutputDirectory(profile: String, dir: String) {
        assertEquals(dir, NativePlatform.profileDir(profile))
        assertEquals("$dir/libdemo.so", NativePlatform.cdylibRelativePath("linux", "demo", profile))
    }

    @Test
    fun resolvesCdylibPathsPerPlatform() {
        assertEquals("release/demo.dll", NativePlatform.cdylibRelativePath("windows", "demo", "release"))
        assertEquals("debug/libdemo.so", NativePlatform.cdylibRelativePath("linux", "demo", "dev"))
        assertEquals(
            "aarch64-apple-darwin/release/libdemo.dylib",
            NativePlatform.cdylibRelativePath("macos", "demo", "release", "aarch64-apple-darwin"),
        )
    }

    @Test
    fun plansTheHostBuildPlusEveryTarget() {
        val builds = NativePlatform.plannedBuilds(
            "windows-x86_64",
            "demo",
            "release",
            mapOf(
                "macos-aarch64" to "aarch64-apple-darwin",
                "linux-x86_64" to "x86_64-unknown-linux-gnu",
            ),
        )
        assertEquals(
            listOf(
                NativePlatform.NativeBuild("windows-x86_64", null, "release/demo.dll"),
                NativePlatform.NativeBuild(
                    "linux-x86_64", "x86_64-unknown-linux-gnu", "x86_64-unknown-linux-gnu/release/libdemo.so",
                ),
                NativePlatform.NativeBuild(
                    "macos-aarch64", "aarch64-apple-darwin", "aarch64-apple-darwin/release/libdemo.dylib",
                ),
            ),
            builds,
        )
    }

    @Test
    fun aTargetBundledIntoTheHostFolderReplacesTheHostBuild() {
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release", mapOf("linux-x86_64" to "x86_64-unknown-linux-gnu"),
        )
        assertEquals(
            listOf(
                NativePlatform.NativeBuild(
                    "linux-x86_64", "x86_64-unknown-linux-gnu", "x86_64-unknown-linux-gnu/release/libdemo.so",
                ),
            ),
            builds,
        )
    }

    @Test
    fun aHostKeyMappedToMuslKeepsTheHostBuild() {
        // The musl triple is bundled where the bridge looks on musl
        // (native/linux-x86_64-musl/), so native/linux-x86_64/ — where a glibc
        // JVM looks — still needs the host build.
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release", mapOf("linux-x86_64" to "x86_64-unknown-linux-musl"),
        )
        assertEquals(
            listOf(
                NativePlatform.NativeBuild("linux-x86_64", null, "release/libdemo.so"),
                NativePlatform.NativeBuild(
                    "linux-x86_64-musl", "x86_64-unknown-linux-musl", "x86_64-unknown-linux-musl/release/libdemo.so",
                ),
            ),
            builds,
        )
    }

    @ParameterizedTest
    @CsvSource(
        "linux-x86_64, x86_64-unknown-linux-gnu, linux-x86_64",
        "linux-x86_64, x86_64-unknown-linux-musl, linux-x86_64-musl",
        "linux-aarch64, aarch64-unknown-linux-musl, linux-aarch64-musl",
        "linux-arm, armv7-unknown-linux-musleabihf, linux-arm-musl",
        "linux-aarch64-musl, aarch64-unknown-linux-musl, linux-aarch64-musl",
        // bundlePlatform keeps an explicit -musl key whatever the triple is; the
        // full plannedBuilds path rejects a non-triple name (see aNonTripleTargetNameIsRejected).
        "linux-x86_64-musl, my-custom-target, linux-x86_64-musl",
        "macos-aarch64, aarch64-apple-darwin, macos-aarch64",
        "windows-x86_64, x86_64-pc-windows-msvc, windows-x86_64",
    )
    fun bundlesMuslTriplesUnderTheMuslClassifier(key: String, triple: String, expected: String) {
        assertEquals(expected, NativePlatform.bundlePlatform(key, triple))
    }

    @Test
    fun plansGlibcAndMuslLibrariesSideBySide() {
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64",
            "demo",
            "release",
            mapOf(
                "linux-x86_64-musl" to "x86_64-unknown-linux-musl",
                "linux-aarch64" to "aarch64-unknown-linux-musl",
            ),
        )
        assertEquals(
            listOf(
                NativePlatform.NativeBuild("linux-x86_64", null, "release/libdemo.so"),
                NativePlatform.NativeBuild(
                    "linux-aarch64-musl", "aarch64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl/release/libdemo.so",
                ),
                NativePlatform.NativeBuild(
                    "linux-x86_64-musl", "x86_64-unknown-linux-musl",
                    "x86_64-unknown-linux-musl/release/libdemo.so",
                ),
            ),
            builds,
        )
    }

    @Test
    fun aMuslHostIsCoveredByAMuslTarget() {
        val viaKey = NativePlatform.plannedBuilds(
            "linux-x86_64-musl", "demo", "release", mapOf("linux-x86_64-musl" to "x86_64-unknown-linux-musl"),
        )
        assertEquals(listOf("x86_64-unknown-linux-musl"), viaKey.map { it.triple })
        val viaTriple = NativePlatform.plannedBuilds(
            "linux-x86_64-musl", "demo", "release", mapOf("linux-x86_64" to "x86_64-unknown-linux-musl"),
        )
        assertEquals(listOf("x86_64-unknown-linux-musl"), viaTriple.map { it.triple })
        // A glibc target does not cover a musl host: the host build is kept.
        val glibc = NativePlatform.plannedBuilds(
            "linux-x86_64-musl", "demo", "release", mapOf("linux-aarch64" to "aarch64-unknown-linux-gnu"),
        )
        assertEquals(
            listOf(
                NativePlatform.NativeBuild("linux-x86_64-musl", null, "release/libdemo.so"),
                NativePlatform.NativeBuild(
                    "linux-aarch64", "aarch64-unknown-linux-gnu", "aarch64-unknown-linux-gnu/release/libdemo.so",
                ),
            ),
            glibc,
        )
    }

    @ParameterizedTest
    @CsvSource(
        "macos-arm64, macos-aarch64",
        "linux-amd64, linux-x86_64",
        "linux-armv7, linux-arm",
        "linux-armhf-musl, linux-arm-musl",
        "windows-arm64, windows-aarch64",
    )
    fun rejectsArchAliasesTheLoaderNeverLooksUp(key: String, suggested: String) {
        val alias = assertThrows<IllegalArgumentException> { NativePlatform.osOfPlatformKey(key) }
        assertTrue(alias.message!!.contains("use '$suggested'"), alias.message)
        assertTrue(alias.message!!.startsWith("vespera.targets key '$key'"), alias.message)
        val named = assertThrows<IllegalArgumentException> {
            NativePlatform.osOfPlatformKey(key, "vespera.nativeJarPlatforms entry")
        }
        assertTrue(named.message!!.startsWith("vespera.nativeJarPlatforms entry '$key'"), named.message)
    }

    @ParameterizedTest
    @CsvSource(
        "linux-arm, linux", "linux-riscv64, linux", "linux-x86-musl, linux", "macos-x86_64, macos",
        "linux-loongarch64, linux", "linux-ppc64, linux", "linux-sparc, linux", "linux-sparcv9, linux",
        "linux-ppc64le, linux", "linux-s390x, linux", "linux-mips64el, linux", "windows-x86, windows",
    )
    fun acceptsAnyArchTheLoaderLooksUp(key: String, os: String) {
        assertEquals(os, NativePlatform.osOfPlatformKey(key))
    }

    @ParameterizedTest
    @CsvSource(
        "windows-x64, x64", "linux-unknown, unknown", "linux-x86_32, x86_32",
        "macos-powerpc, powerpc", "linux-foo_bar, foo_bar",
    )
    fun rejectsAnArchOutsideTheLoaderAllowlist(key: String, arch: String) {
        val rejected = assertThrows<IllegalArgumentException> { NativePlatform.osOfPlatformKey(key) }
        assertTrue(rejected.message!!.startsWith("vespera.targets key '$key'"), rejected.message)
        assertTrue(rejected.message!!.contains("arch '$arch' is not one the bridge loader looks up"), rejected.message)
        assertTrue(rejected.message!!.contains("(allowed: aarch64, arm, loongarch64"), rejected.message)
        val named = assertThrows<IllegalArgumentException> {
            NativePlatform.osOfPlatformKey(key, "vespera.nativeJarPlatforms entry")
        }
        assertTrue(named.message!!.startsWith("vespera.nativeJarPlatforms entry '$key'"), named.message)
    }

    @ParameterizedTest
    @CsvSource(
        "linux-musl", "linux-gnu", "linux-gnueabihf", "linux-musleabihf",
        "windows-msvc", "windows-libc",
    )
    fun rejectsAnAbiOrLibcWordAsTheArch(key: String) {
        val rejected = assertThrows<IllegalArgumentException> { NativePlatform.osOfPlatformKey(key) }
        assertTrue(rejected.message!!.startsWith("vespera.targets key '$key'"), rejected.message)
        assertTrue(rejected.message!!.contains("is an ABI or libc name, not a CPU arch"), rejected.message)
        val named = assertThrows<IllegalArgumentException> {
            NativePlatform.osOfPlatformKey(key, "vespera.nativeJarPlatforms entry")
        }
        assertTrue(named.message!!.startsWith("vespera.nativeJarPlatforms entry '$key'"), named.message)
    }

    @Test
    fun rejectsMuslMisconfigurations() {
        assertThrows<IllegalArgumentException> {
            NativePlatform.bundlePlatform("linux-x86_64-musl", "x86_64-unknown-linux-gnu")
        }
        assertThrows<IllegalArgumentException> { NativePlatform.osOfPlatformKey("macos-aarch64-musl") }
        assertThrows<IllegalArgumentException> { NativePlatform.osOfPlatformKey("linux-x86_64-gnu") }
        val clash = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "windows-x86_64", "demo", "release",
                mapOf(
                    "linux-x86_64" to "x86_64-unknown-linux-musl",
                    "linux-x86_64-musl" to "x86_64-unknown-linux-musl",
                ),
            )
        }
        assertTrue(clash.message!!.contains("native/linux-x86_64-musl/"), clash.message)
    }

    private val muslMaps = listOf(
        "55d0c0a00000-55d0c0a01000 r--p 00000000 00:2f 1234  /usr/lib/jvm/java-17-openjdk/bin/java",
        "7f1c2b000000-7f1c2b014000 r--p 00000000 00:2f 5678  /lib/ld-musl-x86_64.so.1",
        "7ffd1c000000-7ffd1c021000 rw-p 00000000 00:00 0  [stack]",
    )
    private val glibcMaps = listOf(
        "7f1c2b000000-7f1c2b028000 r--p 00000000 08:01 5678  /usr/lib/x86_64-linux-gnu/libc.so.6",
    )

    private fun dirs(vararg entries: Pair<String, List<String>>): (String) -> List<String> =
        { dir -> entries.toMap()[dir].orEmpty() }

    @Test
    fun detectsMuslFromTheMappedLibc() {
        assertTrue(NativePlatform.isMusl(null, { muslMaps }, dirs()))
        // Debian's musl package installs the loader on glibc: the mapping wins.
        assertFalse(
            NativePlatform.isMusl(null, { glibcMaps }, dirs("/lib" to listOf("ld-musl-x86_64.so.1"))),
        )
        assertTrue(NativePlatform.isMusl(null, { listOf("7f-80 r-xp 0 0 1 /lib/libc.musl-aarch64.so.1") }, dirs()))
        assertFalse(NativePlatform.isMusl(null, { listOf("7f-80 r-xp 0 0 1 /lib/libc-2.31.so") }, dirs()))
    }

    @Test
    fun fallsBackToTheLoaderFilesWithoutProc() {
        assertTrue(NativePlatform.isMusl(null, { null }, dirs("/lib" to listOf("ld-musl-aarch64.so.1"))))
        assertFalse(
            NativePlatform.isMusl(
                null,
                { null },
                dirs("/lib" to listOf("ld-musl-x86_64.so.1"), "/lib64" to listOf("ld-linux-x86-64.so.2")),
            ),
        )
        assertFalse(NativePlatform.isMusl(null, { null }, dirs()))
    }

    @ParameterizedTest
    @CsvSource("musl, true", "' MUSL ', true", "glibc, false", "gnu, false")
    fun theOverrideWinsWithoutProbing(override: String, expected: Boolean) {
        assertEquals(
            expected,
            NativePlatform.isMusl(override, { error("must not probe") }, { error("must not probe") }),
        )
    }

    @Test
    fun parsesTheMapsPathColumn() {
        assertEquals("ld-musl-x86_64.so.1", NativePlatform.mappedFileName(muslMaps[1]))
        assertEquals("libc.so.6", NativePlatform.mappedFileName("7f-80 r--p 0 08:01 5 /lib/libc.so.6 (deleted)"))
        assertNull(NativePlatform.mappedFileName(muslMaps[2]))
        assertNull(NativePlatform.mappedFileName("7f-80 rw-p 0 00:00 0 /dir/"))
    }

    @Test
    fun platformKeysCarryTheMuslClassifierOnlyOnLinux() {
        assertEquals("linux-x86_64-musl", NativePlatform.platformKey("linux", "x86_64", true))
        assertEquals("linux-x86_64", NativePlatform.platformKey("linux", "x86_64", false))
        assertEquals("macos-aarch64", NativePlatform.platformKey("macos", "aarch64", true))
        // The real host probe yields a valid key on windows / macos / linux hosts; other
        // hosts (FreeBSD, Solaris, AIX) get an <os>-<arch> key that PLATFORM_KEY rejects.
        val hostOs = NativePlatform.detectOs(System.getProperty("os.name", ""))
        assumeTrue(hostOs in setOf("windows", "macos", "linux"), "host OS $hostOs has no bridge platform key")
        NativePlatform.osOfPlatformKey(NativePlatform.hostPlatform())
    }

    @Test
    fun rejectsMalformedTargets() {
        val badKey = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds("linux-x86_64", "demo", "release", mapOf("darwin-arm64" to "x"))
        }
        assertTrue(badKey.message!!.contains("darwin-arm64"))
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds("linux-x86_64", "demo", "release", mapOf("linux-aarch64" to " "))
        }
    }

    /** An empty triple gets its own message (not the whitespace one), still naming the key. */
    @Test
    fun anEmptyTripleIsRejectedWithItsOwnMessage() {
        val empty = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds("linux-x86_64", "demo", "release", mapOf("linux-aarch64" to ""))
        }
        assertTrue(empty.message!!.startsWith("vespera.targets['linux-aarch64']"), empty.message)
        assertTrue(empty.message!!.contains("empty value"), empty.message)
        assertFalse(empty.message!!.contains("whitespace"), empty.message)
    }

    /**
     * A padded triple passes the arch and OS checks (they read its leading and
     * dash-separated segments), then reaches `cargo --target` with the spaces and
     * fails as an unknown target. The key is named instead.
     */
    @Test
    fun aTripleWithSurroundingWhitespaceIsRejectedNamingTheKey() {
        for (padded in listOf(" aarch64-unknown-linux-gnu", "aarch64-unknown-linux-gnu ")) {
            val rejected = assertThrows<IllegalArgumentException> {
                NativePlatform.plannedBuilds("linux-x86_64", "demo", "release", mapOf("linux-aarch64" to padded))
            }
            assertTrue(rejected.message!!.startsWith("vespera.targets['linux-aarch64']"), rejected.message)
            assertTrue(rejected.message!!.contains("whitespace"), rejected.message)
        }
    }

    /**
     * The key's arch is validated alone; the triple must build that arch too,
     * or an x86_64 library is bundled as `native/linux-aarch64/`.
     */
    @Test
    fun aTripleOfAnotherArchIsRejectedForItsKey() {
        val wrongArch = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("linux-aarch64" to "x86_64-unknown-linux-gnu"),
            )
        }
        assertTrue(wrongArch.message!!.contains("'x86_64-unknown-linux-gnu'"), wrongArch.message)
        assertTrue(wrongArch.message!!.contains("key's arch is 'aarch64'"), wrongArch.message)
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("linux-x86_64-musl" to "aarch64-unknown-linux-musl"),
            )
        }
        // The matching arch (32-bit ARM aliases included) is still accepted.
        val arm = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release", mapOf("linux-arm" to "armv7-unknown-linux-gnueabihf"),
        )
        assertTrue(arm.any { it.platform == "linux-arm" && it.triple == "armv7-unknown-linux-gnueabihf" })
    }

    /**
     * `targets` values are Rust target triples. A custom target spec name
     * passes [NativePlatform.bundlePlatform] (it keeps an explicit -musl key),
     * but [NativePlatform.plannedBuilds] rejects it: its arch segment is not
     * the key's arch, so a custom spec is unsupported in `targets`.
     */
    @Test
    fun aNonTripleTargetNameIsRejected() {
        val custom = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("linux-x86_64-musl" to "my-custom-target"),
            )
        }
        assertTrue(custom.message!!.contains("'my-custom-target'"), custom.message)
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("linux-x86_64" to "my-custom-target"),
            )
        }
    }

    /**
     * A Rust triple may spell its arch differently from the JVM `os.arch` the
     * key names (`i686` for `x86`, `riscv64gc` for `riscv64`, `powerpc64le`
     * for `ppc64le`); the key's arch is the one the bridge probes, so these
     * pairs are accepted, and the key spelled with the triple's name is not.
     */
    @ParameterizedTest
    @CsvSource(
        "windows-x86, i686-pc-windows-msvc, windows-x86",
        "linux-x86, i686-unknown-linux-gnu, linux-x86",
        "linux-riscv64, riscv64gc-unknown-linux-gnu, linux-riscv64",
        "linux-ppc64le, powerpc64le-unknown-linux-gnu, linux-ppc64le",
        "linux-ppc64, powerpc64-unknown-linux-gnu, linux-ppc64",
        "linux-sparcv9, sparc64-unknown-linux-gnu, linux-sparcv9",
        "linux-arm, thumbv7neon-unknown-linux-gnueabihf, linux-arm",
        "linux-arm, armv7-unknown-linux-gnueabihf, linux-arm",
    )
    fun aTripleSpellingTheSameJvmArchIsAccepted(key: String, triple: String, platform: String) {
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release", mapOf(key to triple),
        )
        assertTrue(builds.any { it.platform == platform && it.triple == triple }, builds.toString())
    }

    /**
     * `*-linux-android*` (Bionic) and `*-linux-ohos` triples name the Linux OS
     * but link against a libc the JVM's glibc/musl `linux-<arch>` folder cannot
     * load, so a `linux-<arch>` key may not take them (see [aTripleOfAnotherOsIsRejectedForItsKey]).
     */
    @ParameterizedTest
    @CsvSource(
        "linux-aarch64, aarch64-linux-android",
        "linux-x86_64, x86_64-linux-android",
        "linux-arm, armv7-linux-androideabi",
        "linux-aarch64, aarch64-unknown-linux-ohos",
    )
    fun aBionicOrOhosLinuxTripleIsRejectedForALinuxKey(key: String, triple: String) {
        val error = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds("linux-x86_64", "demo", "release", mapOf(key to triple))
        }
        assertTrue(error.message!!.contains("key's os is 'linux'"), error.message)
    }

    /** The glibc and musl `linux-<arch>` triples stay accepted (the rejection is ABI-specific). */
    @Test
    fun aGlibcOrMuslLinuxTripleIsStillAcceptedForALinuxKey() {
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release",
            mapOf("linux-aarch64" to "aarch64-unknown-linux-gnu", "linux-x86_64" to "x86_64-unknown-linux-musl"),
        )
        assertTrue(builds.any { it.platform == "linux-aarch64" }, builds.toString())
        assertTrue(builds.any { it.platform == "linux-x86_64-musl" }, builds.toString())
    }

    @Test
    fun aKeyWithATripleArchAliasIsRejectedForTheJvmArch() {
        val alias = assertThrows<IllegalArgumentException> {
            NativePlatform.osOfPlatformKey("linux-i686")
        }
        assertTrue(alias.message!!.contains("use 'linux-x86'"), alias.message)
    }

    /**
     * The key's OS selects the library file name, so a triple that builds
     * another OS is rejected too: `windows-x86_64 = x86_64-unknown-linux-gnu`
     * would look for `demo.dll` where Cargo writes `libdemo.so`.
     */
    @Test
    fun aTripleOfAnotherOsIsRejectedForItsKey() {
        val wrongOs = assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("windows-x86_64" to "x86_64-unknown-linux-gnu"),
            )
        }
        assertTrue(wrongOs.message!!.contains("'x86_64-unknown-linux-gnu'"), wrongOs.message)
        assertTrue(wrongOs.message!!.contains("key's os is 'windows'"), wrongOs.message)
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("macos-x86_64" to "x86_64-unknown-linux-gnu"),
            )
        }
        // An iOS (or any other non-darwin Apple) triple is not a macOS build.
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("macos-aarch64" to "aarch64-apple-ios"),
            )
        }
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("macos-aarch64" to "aarch64-apple-ios-sim"),
            )
        }
        // A triple of an OS the plugin does not bundle is not the key's OS either.
        assertThrows<IllegalArgumentException> {
            NativePlatform.plannedBuilds(
                "linux-x86_64", "demo", "release", mapOf("linux-x86_64" to "x86_64-unknown-freebsd"),
            )
        }
        // The matching OS is accepted for every bundled OS.
        val builds = NativePlatform.plannedBuilds(
            "linux-x86_64", "demo", "release",
            mapOf(
                "windows-x86_64" to "x86_64-pc-windows-msvc",
                "macos-aarch64" to "aarch64-apple-darwin",
            ),
        )
        assertTrue(builds.any { it.platform == "windows-x86_64" && it.relativePath.endsWith("demo.dll") })
        assertTrue(builds.any { it.platform == "macos-aarch64" && it.relativePath.endsWith("libdemo.dylib") })
    }

    @ParameterizedTest
    @CsvSource(
        "rust-jni-demo, , rust_jni_demo",
        "rust_jni_demo, , rust_jni_demo",
        "demo, , demo",
        "rust-jni-demo, custom_lib, custom_lib",
        "rust-jni-demo, ' ', rust_jni_demo",
    )
    fun derivesTheLibraryStemLikeCargo(crate: String, libName: String?, expected: String) {
        assertEquals(expected, NativePlatform.libraryStem(crate, libName))
    }

    @Test
    fun hyphenatedCratesMapToUnderscoreLibraryFiles() {
        val stem = NativePlatform.libraryStem("rust-jni-demo")
        assertEquals("release/rust_jni_demo.dll", NativePlatform.cdylibRelativePath("windows", stem, "release"))
        assertEquals("release/librust_jni_demo.so", NativePlatform.cdylibRelativePath("linux", stem, "release"))
    }

    @Test
    fun knowsThePackageSpecWithoutCargoWhenUnambiguous() {
        assertEquals("explicit", NativePlatform.knownPackageSpec("rust_jni_demo", "explicit"))
        assertEquals("rust-jni-demo", NativePlatform.knownPackageSpec("rust-jni-demo"))
        assertNull(NativePlatform.knownPackageSpec("rust_jni_demo"))
        assertNull(NativePlatform.knownPackageSpec("demo", " "))
    }

    @Test
    fun aPaddedPackageOrCrateNameIsRejectedNamingItsKey() {
        for (padded in listOf(" explicit", "explicit ")) {
            val rejected = assertThrows<IllegalArgumentException> {
                NativePlatform.knownPackageSpec("rust_jni_demo", padded)
            }
            assertTrue(rejected.message!!.startsWith("vespera.packageName must not"), rejected.message)
        }
        for (padded in listOf(" rust-jni-demo", "rust-jni-demo ", " rust_jni_demo")) {
            val rejected = assertThrows<IllegalArgumentException> {
                NativePlatform.knownPackageSpec(padded)
            }
            assertTrue(rejected.message!!.startsWith("vespera.crateName must not"), rejected.message)
        }
        val stem = assertThrows<IllegalArgumentException> { NativePlatform.libraryStem("rust_jni_demo ") }
        assertTrue(stem.message!!.startsWith("vespera.crateName must not"), stem.message)
    }

    @Test
    fun aPaddedLibNameIsRejectedNamingItsKey() {
        for (padded in listOf(" custom", "custom ", " custom ")) {
            val rejected = assertThrows<IllegalArgumentException> {
                NativePlatform.libraryStem("rust-jni-demo", padded)
            }
            assertTrue(rejected.message!!.startsWith("vespera.libName must not"), rejected.message)
        }
    }

    private val metadata = """
        {"packages":[{"name":"vespera","version":"0.6.0","dependencies":[{"name":"serde"}],
        "targets":[{"kind":["lib"],"name":"vespera"}]},
        {"name":"rust-jni-demo","version":"0.1.0","dependencies":[{"name":"vespera"}],
        "targets":[{"kind":["cdylib","rlib"],"name":"rust_jni_demo"},{"kind":["bin"],"name":"rust-jni-demo"}]},
        {"name" : "under_score","targets":[{"name":"under_score"}]}],"workspace_members":[]}
    """.trimIndent()

    @ParameterizedTest
    @CsvSource(
        // The demo's underscore crateName resolves to its hyphenated package.
        "rust_jni_demo, rust-jni-demo",
        // A genuinely underscored package keeps its name.
        "under_score, under_score",
        "vespera, vespera",
        // Unknown names fall back unchanged (cargo reports the error).
        "missing_crate, missing_crate",
    )
    fun resolvesThePackageFromCargoMetadata(crate: String, expected: String) {
        assertEquals(expected, NativePlatform.resolvePackageName(crate, metadata))
    }

    @Test
    fun anExactUnderscorePackageWinsOverAHyphenatedTwin() {
        // Cargo accepts both names in one workspace; the hyphenated one is listed first.
        val twins = """
            {"packages":[{"name":"rust-jni-demo","targets":[{"name":"rust_jni_demo"}]},
            {"name":"rust_jni_demo","targets":[{"name":"rust_jni_demo"}]}]}
        """.trimIndent()
        assertEquals("rust_jni_demo", NativePlatform.resolvePackageName("rust_jni_demo", twins))
        assertEquals("rust-jni-demo", NativePlatform.resolvePackageName("rust-jni-demo", twins))
    }

    @Test
    fun fallsBackToTheCrateNameWithoutMetadata() {
        assertEquals("rust_jni_demo", NativePlatform.resolvePackageName("rust_jni_demo", null))
        assertEquals("rust_jni_demo", NativePlatform.resolvePackageName("rust_jni_demo", ""))
        assertEquals("rust_jni_demo", NativePlatform.resolvePackageName("rust_jni_demo", "not json"))
        assertEquals("rust_jni_demo", NativePlatform.resolvePackageName("rust_jni_demo", "[]"))
    }

    @Test
    fun onlyPackageNamesCountNotTargetOrDependencyNames() {
        // Package `my_api` with `[[bin]] name = "my-api"` and a dependency
        // `my-api` elsewhere: neither is a package, so `my_api` stays.
        val json = """
            {"packages":[{"name":"my_api","dependencies":[{"name":"my-api"}],
            "targets":[{"kind":["cdylib"],"name":"my_api"},{"kind":["bin"],"name":"my-api"}]}]}
        """.trimIndent()
        assertEquals("my_api", NativePlatform.resolvePackageName("my_api", json))
    }
}
