package kr.devfive.vespera

import org.gradle.testkit.runner.GradleRunner
import org.gradle.testkit.runner.TaskOutcome
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.util.zip.ZipFile

/**
 * TestKit: per-platform native jars (`vespera.nativeJarPlatforms`) and their
 * `vesperaNative` publication. Every platform is packaged from prebuilt files
 * (nothing is compiled), so the expectations are host-independent.
 */
class NativeJarsFunctionalTest {
    @TempDir
    lateinit var dir: File

    private val host = NativePlatform.hostPlatform()
    private val hostOs = host.substringBefore('-')

    private val platforms = mapOf(
        "linux-x86_64" to "libdemo.so",
        "linux-aarch64-musl" to "libdemo.so",
        "macos-aarch64" to "libdemo.dylib",
        "windows-x86_64" to "demo.dll",
    )

    private fun write(path: String, text: String = path) {
        val f = File(dir, path)
        f.parentFile.mkdirs()
        f.writeText(text)
    }

    private fun prebuilt(only: Map<String, String> = platforms) =
        only.forEach { (platform, lib) -> write("prebuilt/native/$platform/$lib", "lib for $platform") }

    private fun setUp(vesperaBlock: String, plugins: String = "`maven-publish`") {
        write("settings.gradle.kts", "rootProject.name = \"myapp-native\"\n")
        write(
            "build.gradle.kts",
            """
            plugins {
                $plugins
                id("kr.devfive.vespera-bridge")
            }
            group = "com.acme"
            version = "0.1.0"
            vespera {
                crateName.set("demo")
                bridgeVersion.set("0.0.0-test")
            $vesperaBlock
            }
            """.trimIndent() + if ("maven-publish" in plugins) {
                "\npublishing { repositories { maven { name = \"test\"; url = uri(\"repo\") } } }\n"
            } else {
                "\n"
            },
        )
    }

    private val platformList = platforms.keys.joinToString { "\"$it\"" }

    private fun run(vararg args: String) = GradleRunner.create()
        .withProjectDir(dir)
        .withPluginClasspath()
        .withArguments(*args, "--stacktrace")

    private fun fileEntries(jar: File): List<String> =
        ZipFile(jar).use { zip -> zip.entries().toList().filterNot { it.isDirectory }.map { it.name }.sorted() }

    private fun entryText(jar: File, name: String): String =
        ZipFile(jar).use { zip -> zip.getInputStream(zip.getEntry(name)).readBytes().toString(Charsets.US_ASCII) }

    /** The sidecar the plugin writes for a library holding `text`: digest line + cross-check line. */
    private fun sidecarOf(text: String, lib: String): String {
        val bytes = text.toByteArray()
        val sha = java.security.MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        val crc = java.util.zip.CRC32().apply { update(bytes) }.value
        return "$sha  $lib\n# vespera-native size=${bytes.size} crc32=${"%08x".format(crc)}\n"
    }

    /**
     * A native jar carries a digest sidecar written from the library it
     * packages: a `.sha256` shipped in the source directory (here one that
     * describes another build) is never copied, and a rebuilt library gets a
     * new sidecar.
     */
    @Test
    fun nativeJarGeneratesItsSidecarAndNeverShipsAUserOne() {
        write("prebuilt/native/linux-x86_64/libdemo.so", "first build")
        write("prebuilt/native/linux-x86_64/libdemo.so.sha256", "0".repeat(64) + "  libdemo.so\n")
        write("prebuilt/native/linux-x86_64/libhelper.so", "a second library")
        setUp(
            """
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.add("linux-x86_64")
            """,
            plugins = "base",
        )

        val result = run("nativeJars").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":stageNativeJarLinuxX86_64")?.outcome)
        val jar = File(dir, "build/libs/myapp-native-0.1.0-linux-x86_64.jar")
        assertEquals(
            listOf(
                "META-INF/MANIFEST.MF",
                "native/linux-x86_64/libdemo.so",
                "native/linux-x86_64/libdemo.so.sha256",
                "native/linux-x86_64/libhelper.so",
                "native/linux-x86_64/libhelper.so.sha256",
            ),
            fileEntries(jar),
        )
        assertEquals("first build", entryText(jar, "native/linux-x86_64/libdemo.so"))
        assertEquals(sidecarOf("first build", "libdemo.so"), entryText(jar, "native/linux-x86_64/libdemo.so.sha256"))
        assertEquals(
            sidecarOf("a second library", "libhelper.so"),
            entryText(jar, "native/linux-x86_64/libhelper.so.sha256"),
        )
        // What the loader cross-checks: the recorded size / CRC-32 are the jar entry's own.
        ZipFile(jar).use { zip ->
            val entry = zip.getEntry("native/linux-x86_64/libdemo.so")
            val meta = entryText(jar, "native/linux-x86_64/libdemo.so.sha256").lines()[1]
            assertEquals("# vespera-native size=${entry.size} crc32=${"%08x".format(entry.crc)}", meta)
        }

        // A rebuilt library: the sidecar follows it.
        write("prebuilt/native/linux-x86_64/libdemo.so", "second build!")
        val again = run("nativeJars").build()
        assertEquals(TaskOutcome.SUCCESS, again.task(":nativeJarLinuxX86_64")?.outcome)
        assertEquals(
            sidecarOf("second build!", "libdemo.so"),
            entryText(jar, "native/linux-x86_64/libdemo.so.sha256"),
        )
        // Nothing changed: both tasks are up to date (the generated sidecars are no moving input).
        val idle = run("nativeJars").build()
        assertEquals(TaskOutcome.UP_TO_DATE, idle.task(":stageNativeJarLinuxX86_64")?.outcome)
        assertEquals(TaskOutcome.UP_TO_DATE, idle.task(":nativeJarLinuxX86_64")?.outcome)
    }

    @Test
    fun digestSidecarIsTheSha256sumLinePlusTheCrossCheckLine() {
        write("lib/libdemo.so", "some library bytes")
        val text = VesperaBridgePlugin.digestSidecar(File(dir, "lib/libdemo.so"))
        assertEquals(sidecarOf("some library bytes", "libdemo.so"), text)
        val lines = text.split("\n")
        assertEquals(3, lines.size, "two lines, each ended by a newline")
        assertTrue(Regex("[0-9a-f]{64}  libdemo\\.so").matches(lines[0]), lines[0])
        assertTrue(Regex("# vespera-native size=18 crc32=[0-9a-f]{8}").matches(lines[1]), lines[1])
        // An empty file: size 0, CRC-32 0.
        write("lib/empty.so", "")
        assertTrue(VesperaBridgePlugin.digestSidecar(File(dir, "lib/empty.so")).endsWith("size=0 crc32=00000000\n"))
    }

    @Test
    fun taskNamesAreCamelCasedPlatforms() {
        assertEquals("stageNativeJarLinuxX86_64Musl", NativeJars.stageTaskName("linux-x86_64-musl"))
        assertEquals("nativeJarLinuxX86_64", NativeJars.taskName("linux-x86_64"))
        assertEquals("nativeJarLinuxAarch64Musl", NativeJars.taskName("linux-aarch64-musl"))
        assertEquals("nativeJarWindowsX86_64", NativeJars.taskName("windows-x86_64"))
    }

    @Test
    fun requireLibraryNamesTheMissingFileAndTheFolderContents() {
        write("prebuilt/native/linux-x86_64/libother.so")
        val prebuilt = File(dir, "prebuilt")

        val wrongName = assertThrows(IllegalArgumentException::class.java) {
            NativeJars.requireLibrary("linux-x86_64", prebuilt, "libdemo.so")
        }
        assertTrue(wrongName.message!!.contains("libdemo.so not found"), wrongName.message)
        assertTrue(wrongName.message!!.contains("[libother.so]"), wrongName.message)
        assertThrows(IllegalArgumentException::class.java) {
            NativeJars.requireLibrary("macos-aarch64", prebuilt, null)
        }
        assertThrows(IllegalArgumentException::class.java) { NativeJars.requireLibrary("linux-x86_64", null, null) }
        NativeJars.requireLibrary("linux-x86_64", prebuilt, null)
        NativeJars.requireLibrary("linux-x86_64", prebuilt, "libother.so")
    }

    @Test
    fun publishesOneClassifierJarPerPlatform() {
        prebuilt()
        setUp(
            """
                bundleNative.set(false)
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.addAll(listOf($platformList))
            """,
        )

        val result = run("publishAllPublicationsToTestRepository").build()

        val module = File(dir, "repo/com/acme/myapp-native/0.1.0")
        platforms.forEach { (platform, lib) ->
            assertEquals(TaskOutcome.SUCCESS, result.task(":${NativeJars.taskName(platform)}")?.outcome)
            val jar = File(module, "myapp-native-0.1.0-$platform.jar")
            assertTrue(jar.isFile, "missing $jar")
            assertEquals(
                listOf("META-INF/MANIFEST.MF", "native/$platform/$lib", "native/$platform/$lib.sha256"),
                fileEntries(jar),
            )
            assertEquals(sidecarOf("lib for $platform", lib), entryText(jar, "native/$platform/$lib.sha256"))
        }
        // Classifier artifacts only: no main jar, pom packaging.
        assertFalse(File(module, "myapp-native-0.1.0.jar").exists())
        val pom = File(module, "myapp-native-0.1.0.pom").readText()
        assertTrue(pom.contains("<packaging>pom</packaging>"), pom)
        assertTrue(pom.contains("<artifactId>myapp-native</artifactId>"), pom)
    }

    @Test
    fun extraNativeLibsIsTheDefaultSourceAndOnlyTheNamedPlatformIsPackaged() {
        prebuilt()
        setUp(
            """
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.add("macos-aarch64")
            """,
            plugins = "base",
        )

        val result = run("nativeJars").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":nativeJarMacosAarch64")?.outcome)
        assertNull(result.task(":bundleNativeLib"), "no java plugin: nothing is bundled")
        val jar = File(dir, "build/libs/myapp-native-0.1.0-macos-aarch64.jar")
        assertEquals(
            listOf(
                "META-INF/MANIFEST.MF",
                "native/macos-aarch64/libdemo.dylib",
                "native/macos-aarch64/libdemo.dylib.sha256",
            ),
            fileEntries(jar),
        )
    }

    @Test
    fun eagerlyRealisedNativeJarSeesValuesSetAfterIt() {
        // `tasks.withType<Jar> {}` realises each native jar task the moment
        // its platform is added, before nativeJarsDir / libName are set.
        write("prebuilt/native/macos-aarch64/libcustom.dylib", "custom")
        write("settings.gradle.kts", "rootProject.name = \"myapp-native\"\n")
        write(
            "build.gradle.kts",
            """
            plugins {
                base
                id("kr.devfive.vespera-bridge")
            }
            version = "0.1.0"
            tasks.withType<Jar> { }
            vespera {
                crateName.set("demo")
                bridgeVersion.set("0.0.0-test")
                nativeJarPlatforms.add("macos-aarch64")
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                libName.set("custom")
            }
            """.trimIndent(),
        )

        val result = run("nativeJars").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":nativeJarMacosAarch64")?.outcome)
        val jar = File(dir, "build/libs/myapp-native-0.1.0-macos-aarch64.jar")
        assertEquals(
            listOf(
                "META-INF/MANIFEST.MF",
                "native/macos-aarch64/libcustom.dylib",
                "native/macos-aarch64/libcustom.dylib.sha256",
            ),
            fileEntries(jar),
        )
    }

    /**
     * The library check depends on the expected file name: after a rename the
     * jar task must run again (and fail), not stay up to date and keep a jar
     * without the library the application now loads.
     */
    @Test
    fun aRenamedLibraryIsCheckedAgainInsteadOfLeavingTheJarUpToDate() {
        prebuilt(mapOf("linux-x86_64" to "libdemo.so"))
        setUp(
            """
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.add("linux-x86_64")
            """,
        )
        run("nativeJars").build()

        val script = File(dir, "build.gradle.kts")
        script.writeText(script.readText().replace("crateName.set(\"demo\")", "crateName.set(\"renamed\")"))
        val result = run("nativeJars").buildAndFail()

        assertTrue(result.output.contains("Native jar 'linux-x86_64'"), result.output)
        assertTrue(result.output.contains("librenamed.so"), result.output)
    }

    @Test
    fun missingPlatformLibraryFailsWithItsPath() {
        prebuilt(mapOf("linux-x86_64" to "libdemo.so"))
        setUp(
            """
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.addAll(listOf("linux-x86_64", "windows-x86_64"))
            """,
        )

        val result = run("nativeJars").buildAndFail()

        assertTrue(result.output.contains("Native jar 'windows-x86_64'"), result.output)
        assertTrue(result.output.contains("demo.dll"), result.output)
    }

    @Test
    fun missingSourceDirectoryFailsWithTheFriendlyMessage() {
        setUp("""    nativeJarPlatforms.add("linux-x86_64")""", plugins = "base")

        val result = run("nativeJars").buildAndFail()

        assertTrue(result.output.contains("vespera.nativeJarPlatforms needs vespera.nativeJarsDir"), result.output)
    }

    @Test
    fun invalidPlatformKeyIsRejected() {
        setUp("""    nativeJarPlatforms.add("solaris-sparc")""")

        val result = run("tasks").buildAndFail()

        assertTrue(
            result.output.contains("vespera.nativeJarPlatforms entry 'solaris-sparc' must look like '<os>-<arch>'"),
            result.output,
        )
        assertFalse(result.output.contains("vespera.targets key"), "names the property that was set")
    }

    @Test
    fun aliasedPlatformKeyNamesNativeJarPlatforms() {
        setUp("""    nativeJarPlatforms.add("linux-amd64")""")

        val result = run("tasks").buildAndFail()

        assertTrue(
            result.output.contains("vespera.nativeJarPlatforms entry 'linux-amd64': the bridge loader"),
            result.output,
        )
        assertTrue(result.output.contains("use 'linux-x86_64'"), result.output)
    }

    @Test
    fun bundleNativeFalseNeedsNoLocalCdylib() {
        // A consumer app taking its library from native jars: no Cargo output exists.
        setUp(
            """
                cargoRoot.set(layout.projectDirectory.dir("rust"))
                bundleNative.set(false)
            """,
            plugins = "java",
        )

        val result = run("processResources").build()

        assertNull(result.task(":bundleNativeLib"), result.output)
        assertNull(result.task(":verifyNativeLibs"), result.output)
        assertFalse(File(dir, "build/resources/main/native").exists())
    }

    @Test
    fun bundleNativeDefaultStillBundlesTheHostLibrary() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib", "host")
        setUp("""    cargoRoot.set(layout.projectDirectory.dir("rust"))""", plugins = "java")

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("host", File(dir, "build/resources/main/native/$host/$hostLib").readText())
    }

    @Test
    fun nativeJarsAreConfigurationCacheCompatible() {
        prebuilt()
        setUp(
            """
                bundleNative.set(false)
                nativeJarsDir.set(layout.projectDirectory.dir("prebuilt"))
                nativeJarPlatforms.addAll(listOf($platformList))
            """,
        )

        val first = run("publishAllPublicationsToTestRepository", "--configuration-cache").build()
        File(dir, "build").deleteRecursively()
        val second = run("publishAllPublicationsToTestRepository", "--configuration-cache").build()

        assertTrue(first.output.contains("Configuration cache entry stored"), first.output)
        assertTrue(second.output.contains("Reusing configuration cache"), second.output)
        assertFalse(second.output.contains("problems were found"), second.output)
        assertEquals(TaskOutcome.SUCCESS, second.task(":nativeJarWindowsX86_64")?.outcome)
        assertTrue(File(dir, "build/libs/myapp-native-0.1.0-linux-aarch64-musl.jar").isFile)
    }
}
