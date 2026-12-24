package kr.devfive.vespera

import org.gradle.testkit.runner.BuildResult
import org.gradle.testkit.runner.GradleRunner
import org.gradle.testkit.runner.TaskOutcome
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.nio.file.InvalidPathException
import java.util.jar.JarOutputStream
import java.util.zip.ZipFile

/**
 * TestKit: what a user meets from one build to the next, in a directory with
 * spaces and letters outside ASCII. Each test goes through its steps in one
 * project, all in the one TestKit directory (and daemon) of the suite.
 */
class UserBuildFunctionalTest {
    @TempDir
    lateinit var tmp: File

    private val host = NativePlatform.hostPlatform()
    private val library = NativePlatform.mapLibraryName(host.substringBefore('-'), "demo")

    private val dir: File by lazy {
        // A JVM whose file names are ASCII only (LANG=C) can create just the plain name.
        val name = try {
            "내 앱 ü (1)".also { tmp.toPath().resolve(it) }
        } catch (e: InvalidPathException) {
            "my app (1)"
        }
        File(tmp, name).also { it.mkdirs() }
    }

    private fun write(path: String, text: String) = File(dir, path).apply {
        parentFile.mkdirs()
        writeText(text)
    }

    private fun runner(vararg args: String) = GradleRunner.create()
        .withProjectDir(dir)
        .withPluginClasspath()
        .withArguments(*args)

    /** `jar` as a user builds it: the bridge dependency resolves (the configuration cache stores it). */
    private fun writeProject(vesperaBlock: String = "", extra: String = "") {
        val bridge = write("repo/kr/devfive/vespera-bridge/0.0.0-test/vespera-bridge-0.0.0-test.jar", "")
        JarOutputStream(bridge.outputStream()).close()
        write(
            "settings.gradle.kts",
            """
            dependencyResolutionManagement {
                repositories { maven { url = uri("repo"); metadataSources { artifact() } } }
            }
            rootProject.name = "consumer"
            """.trimIndent(),
        )
        write(
            "build.gradle.kts",
            """
            plugins {
                java
                `maven-publish`
                id("kr.devfive.vespera-bridge")
            }
            vespera {
                crateName.set("demo")
                cargoRoot.set(layout.projectDirectory.dir("rust"))
                bridgeVersion.set("0.0.0-test")
                $vesperaBlock
            }
            $extra
            """.trimIndent(),
        )
    }

    /** The tasks a build did work in. */
    private fun BuildResult.worked(): Set<String> =
        tasks.filter { it.outcome != TaskOutcome.UP_TO_DATE && it.outcome != TaskOutcome.NO_SOURCE }
            .map { it.path.removePrefix(":") }.toSet()

    private fun jarEntry(name: String): String = ZipFile(File(dir, "build/libs/consumer.jar")).use { zip ->
        zip.getInputStream(zip.getEntry(name)).use { it.readBytes().toString(Charsets.UTF_8) }
    }

    private val reused = "Reusing configuration cache"

    @Test
    fun aBuildRunsOnlyWhatAChangeTouches() {
        writeProject()
        val built = write("rust/target/release/$library", "first!")
        fun jar() = runner("jar", "--configuration-cache")

        val first = jar().build()
        assertTrue(first.output.contains("Configuration cache entry stored"), first.output)
        val firstSidecar = jarEntry("native/$host/$library.sha256")

        val idle = jar().build()
        assertTrue(idle.output.contains(reused), idle.output)
        assertEquals(emptySet<String>(), idle.worked(), idle.output)

        // Rebuilt with other bytes of the same size: bundled and digested again.
        built.writeText("second")
        val rebuilt = jar().build()
        assertTrue(rebuilt.output.contains(reused), rebuilt.output)
        assertEquals(setOf("bundleNativeLib", "processResources", "classes", "jar"), rebuilt.worked())
        assertEquals("second", jarEntry("native/$host/$library"))
        assertEquals(VesperaBridgePlugin.digestSidecar(built), jarEntry("native/$host/$library.sha256"))
        assertFalse(firstSidecar == jarEntry("native/$host/$library.sha256"))

        // Written again by Cargo with the same bytes: only the library is looked at.
        built.setLastModified(built.lastModified() + 5_000)
        assertEquals(emptySet<String>(), jar().build().worked())

        // A setting names another library.
        writeProject("cargoProfile.set(\"dev\")")
        write("rust/target/debug/$library", "debug")
        assertEquals(setOf("bundleNativeLib", "processResources", "classes", "jar"), jar().build().worked())
        assertEquals("debug", jarEntry("native/$host/$library"))

        // The library is gone: an entry that is reused and tasks that were up to date do not hide it.
        jar().build()
        File(dir, "rust/target/debug/$library").delete()
        val missing = jar().buildAndFail()
        assertTrue(missing.output.contains(reused), missing.output)
        assertTrue(missing.output.contains("Native library not found"), missing.output)
        write("rust/target/debug/$library", "back")
        jar().build()
        assertEquals("back", jarEntry("native/$host/$library"))
    }

    /** `expand` / `filter` on the whole task rewrites the library too: the sidecar is then of other bytes. */
    @Test
    fun aResourceFilterThatRewritesTheLibraryIsNamed() {
        write("rust/target/release/$library", "library")
        write("src/main/resources/application.yml", "a: library")

        writeProject(extra = "tasks.processResources { filter { it.replace(\"library\", \"other\") } }")
        val all = runner("processResources").build().output
        assertTrue(all.contains("processResources changed native/$host/$library"), all)
        assertTrue(all.contains("filesMatching"), all)

        writeProject(
            extra = "tasks.processResources { filesMatching(\"*.yml\") { filter { it.replace(\"library\", \"other\") } } }",
        )
        val textOnly = runner("processResources").build().output
        assertFalse(textOnly.contains("processResources changed"), textOnly)
        assertEquals("a: other", File(dir, "build/resources/main/application.yml").readText().trim())
    }

    @Test
    fun aBuildWithoutTheLibraryConfiguresNoTaskOfThePlugin() {
        writeProject(
            "nativeJarPlatforms.addAll(listOf(\"linux-x86_64\", \"linux-aarch64\")); autoBuildCargo.set(true)",
            "tasks.configureEach { println(\"CONFIGURED \" + name) }",
        )

        val output = runner("compileJava").build().output

        val configured = output.lines().filter { it.startsWith("CONFIGURED ") }.map { it.substringAfter(' ') }
        assertTrue("compileJava" in configured, output)
        assertEquals(
            emptyList<String>(),
            configured.filter { it.contains("native", ignoreCase = true) || it.contains("cargo", ignoreCase = true) },
        )
    }

    /**
     * The README promises Gradle 8.4. What decides it is the Kotlin metadata of the classes a
     * `build.gradle.kts` names: a Gradle that cannot read it stops with "Protocol message contained
     * an invalid tag (zero)" (8.0 and 7.6 do). 2.2 was tried with 8.4, 8.5, 8.10, 8.14 and 9.9; when a
     * new Gradle wrapper compiles the plugin with a later one, try them again and correct the README.
     */
    @Test
    fun theKotlinMetadataIsTheOneTriedWithTheOldestGradle() {
        val metadata = VesperaBridgeExtension::class.java.getAnnotation(Metadata::class.java)

        assertEquals(listOf(2, 2), metadata.metadataVersion.take(2))
    }

    @Test
    fun theGroovyDslTakesEverySetting() {
        write("settings.gradle", "rootProject.name = 'consumer'\n")
        write(
            "build.gradle",
            """
            plugins {
                id 'java'
                id 'maven-publish'
                id 'kr.devfive.vespera-bridge'
            }
            vespera {
                crateName = "de${'$'}{'mo'}"
                cargoRoot = layout.projectDirectory.dir('rust')
                bridgeVersion = '0.0.0-test'
                autoBuildCargo = false
                cargoProfile = 'release'
                targets = ['windows-aarch64': 'aarch64-pc-windows-msvc']
                nativeJarsDir = file('prebuilt')
                nativeJarPlatforms << 'macos-x86_64'
                nativeJarPlatforms.addAll(['x86_64', 'aarch64'].collect { "linux-${'$'}{it}" })
            }
            """.trimIndent(),
        )
        write("rust/target/release/$library", "host")
        write("rust/target/aarch64-pc-windows-msvc/release/demo.dll", "cross")
        write("prebuilt/native/macos-x86_64/libdemo.dylib", "macos")
        for (arch in listOf("x86_64", "aarch64")) write("prebuilt/native/linux-$arch/libdemo.so", arch)

        val result = runner("jar", "nativeJars", "generatePomFileForVesperaNativePublication").build()

        assertEquals("cross", jarEntry("native/windows-aarch64/demo.dll"))
        assertEquals("host", jarEntry("native/$host/$library"))
        for (task in listOf("nativeJarMacosX86_64", "nativeJarLinuxX86_64", "nativeJarLinuxAarch64")) {
            assertEquals(TaskOutcome.SUCCESS, result.task(":$task")?.outcome, result.output)
        }
    }

    @Test
    fun aCargoBuildThatCannotStartSaysWhatToDo() {
        // Linux and macOS: a daemon of its own, because a JVM keeps the PATH its first process saw.
        if (!host.startsWith("windows")) write("gradle.properties", "org.gradle.jvmargs=-Xmx300m\n")
        val noCargo = System.getenv().filterKeys { !it.equals("PATH", ignoreCase = true) } +
            ("PATH" to File(tmp, "empty").path)
        fun failure() = runner("jar").withEnvironment(noCargo).buildAndFail().output
        writeProject("autoBuildCargo.set(true)")

        val noRoot = failure()
        assertTrue(noRoot.contains("vespera.cargoRoot ("), noRoot)
        assertTrue(noRoot.contains("rust) is not a directory"), noRoot)
        assertFalse(noRoot.contains("cargo metadata"), noRoot)

        File(dir, "rust").mkdirs()
        val output = failure()
        assertTrue(output.contains("`cargo` could not be started"), output)
        assertTrue(output.contains("https://rustup.rs"), output)
        assertTrue(output.contains("vespera.autoBuildCargo = false"), output)
        // Not the advice of the package lookup, which would not help.
        assertFalse(output.contains("vespera.packageName"), output)
    }

    /** `cargo build` writes where the library is read from, whatever `CARGO_TARGET_DIR` says. */
    @Test
    fun cargoWritesWhereTheLibraryIsReadFrom() {
        val print = "tasks.named<kr.devfive.vespera.CargoBuildTask>(\"cargoBuild\") {\n" +
            "    doFirst { println(\"WRITES \" + cargoTargetDir.orNull); throw StopExecutionException() }\n}"
        // Only the end: the console may have no letters outside ASCII.
        fun target() = runner("cargoBuild").build().output.lines().single { it.startsWith("WRITES ") }

        writeProject(extra = print)
        assertTrue(target().endsWith(File("/rust/target").path))

        writeProject("targetDir.set(layout.projectDirectory.dir(\"elsewhere\"))", print)
        assertTrue(target().endsWith(File("/elsewhere").path))
    }

    /** A crate that is no cdylib builds well and writes no library. */
    @Test
    fun aCargoBuildThatWritesNoLibraryNamesTheCrateType() {
        writeProject(
            "autoBuildCargo.set(true)",
            "tasks.named(\"cargoBuild\") { doFirst { throw StopExecutionException() } }",
        )

        val output = runner("jar").buildAndFail().output

        assertTrue(output.contains("Native library not found: "), output)
        assertTrue(output.contains("crate-type = [\"cdylib\"]"), output)
        assertFalse(output.contains("or set vespera.autoBuildCargo = true"), output)
    }
}
