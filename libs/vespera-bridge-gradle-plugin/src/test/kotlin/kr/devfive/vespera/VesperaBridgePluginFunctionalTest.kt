package kr.devfive.vespera

import org.gradle.testkit.runner.GradleRunner
import org.gradle.testkit.runner.TaskOutcome
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Assumptions.assumeTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.util.concurrent.TimeUnit

/** TestKit: bundling of host + cross-built + extra libraries into the jar resources. */
class VesperaBridgePluginFunctionalTest {
    @TempDir
    lateinit var dir: File

    private val host = NativePlatform.hostPlatform()
    private val hostOs = host.substringBefore('-')

    // Cross / prebuilt platforms that never coincide with the host's own
    // slot (the host build would overwrite them on an aarch64 runner).
    private val crossPlatform = if (host == "linux-aarch64") "linux-x86_64" else "linux-aarch64"
    private val crossTriple =
        if (host == "linux-aarch64") "x86_64-unknown-linux-gnu" else "aarch64-unknown-linux-gnu"
    private val extraPlatform = if (host == "macos-aarch64") "macos-x86_64" else "macos-aarch64"

    private fun write(path: String, text: String = path) {
        val f = File(dir, path)
        f.parentFile.mkdirs()
        f.writeText(text)
    }

    private fun setUp(
        vesperaBlock: String,
        crateName: String = "demo",
        bridgeVersion: String? = "0.0.0-test",
        extra: String = "",
    ) {
        write("settings.gradle.kts", "rootProject.name = \"consumer\"\n")
        val bridgeLine = bridgeVersion?.let { "bridgeVersion.set(\"$it\")" } ?: ""
        write(
            "build.gradle.kts",
            """
            plugins {
                java
                id("kr.devfive.vespera-bridge")
            }
            vespera {
                crateName.set("$crateName")
                cargoRoot.set(layout.projectDirectory.dir("rust"))
                $bridgeLine
            $vesperaBlock
            }
            $extra
            """.trimIndent(),
        )
    }

    private fun run(vararg args: String) = GradleRunner.create()
        .withProjectDir(dir)
        .withPluginClasspath()
        .withArguments(*args, "--stacktrace")

    private fun resource(path: String) = File(dir, "build/resources/main/native/$path")

    /** Stub the cargo invocation: print the planned commands instead of running them. */
    private val printCommands = """
                tasks.named<kr.devfive.vespera.CargoBuildTask>("cargoBuild") {
                    doFirst { println("CMDS=" + plannedCommands()); throw StopExecutionException() }
                }
    """

    /**
     * Like [printCommands], but also writes the declared `cargo-marker` output
     * before stopping, so an up-to-date check can see a real, present output.
     */
    private val markingPrintCommands = """
                tasks.named<kr.devfive.vespera.CargoBuildTask>("cargoBuild") {
                    doFirst {
                        println("CMDS=" + plannedCommands())
                        project.layout.buildDirectory.file("cargo-marker").get().asFile
                            .also { it.parentFile.mkdirs(); it.writeText("ran") }
                        throw StopExecutionException()
                    }
                }
    """

    @Test
    fun bundlesHostTargetsAndExtraLibraries() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib", "host")
        write("rust/target/$crossTriple/release/libdemo.so", "cross")
        write("prebuilt/native/$extraPlatform/libdemo.dylib", "extra")
        write("prebuilt/native/$crossPlatform/libdemo.so", "stale extra")
        write("prebuilt/native/$extraPlatform/libdemo.dylib.sha256", "stale sidecar")
        write("prebuilt/README.txt", "not bundled")
        setUp(
            """
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
                targets.put("$crossPlatform", "$crossTriple")
            """,
        )

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("host", resource("$host/$hostLib").readText())
        // The local cross build wins over the prebuilt copy of the same file.
        assertEquals("cross", resource("$crossPlatform/libdemo.so").readText())
        assertEquals("extra", resource("$extraPlatform/libdemo.dylib").readText())
        assertFalse(File(dir, "build/resources/main/README.txt").exists())
        // Every bundled library gets a `sha256sum`-format digest sidecar for the loader;
        // a sidecar shipped in extraNativeLibs is recomputed, never copied.
        assertEquals(sidecarOf("host", hostLib), resource("$host/$hostLib.sha256").readText())
        assertEquals(sidecarOf("cross", "libdemo.so"), resource("$crossPlatform/libdemo.so.sha256").readText())
        assertEquals(sidecarOf("extra", "libdemo.dylib"),
            resource("$extraPlatform/libdemo.dylib.sha256").readText())
        assertFalse(resource("$extraPlatform/libdemo.dylib.sha256.sha256").exists())
    }

    /** The plugin's sidecar for a library holding `text`: `sha256sum` line + size / CRC-32 line. */
    private fun sidecarOf(text: String, lib: String): String {
        val crc = java.util.zip.CRC32().apply { update(text.toByteArray()) }.value
        return "${sha256Hex(text)}  $lib\n# vespera-native size=${text.toByteArray().size} crc32=${"%08x".format(crc)}\n"
    }

    private fun sha256Hex(text: String): String =
        java.security.MessageDigest.getInstance("SHA-256").digest(text.toByteArray())
            .joinToString("") { "%02x".format(it) }

    @Test
    fun droppedTargetLeavesNoStaleLibraryInTheJar() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib", "host")
        write("rust/target/$crossTriple/release/libdemo.so", "cross")
        setUp("""    targets.put("$crossPlatform", "$crossTriple")""")
        run("jar").build()
        val stale = "native/$crossPlatform/libdemo.so"
        assertTrue(jarEntries().contains(stale), jarEntries().toString())

        // The cross target is removed from the build: its library must not linger.
        setUp("")
        val result = run("jar").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertFalse(File(dir, "build/generated/vesperaNativeResources/$stale").exists())
        assertFalse(jarEntries().contains(stale), jarEntries().toString())
        assertTrue(jarEntries().contains("native/$host/$hostLib"), jarEntries().toString())
    }

    private fun jarEntries(): Set<String> {
        val jar = File(dir, "build/libs").listFiles { f -> f.name.endsWith(".jar") }!!.single()
        return java.util.zip.ZipFile(jar).use { zip -> zip.entries().asSequence().map { it.name }.toSet() }
    }

    @Test
    fun hyphenatedCrateNameBundlesTheUnderscoreLibraryFile() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "rust_jni_demo")
        write("rust/target/release/$hostLib", "hyphen")
        setUp("", crateName = "rust-jni-demo")

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("hyphen", resource("$host/$hostLib").readText())
    }

    @Test
    fun underscoreCrateNameStillBundles() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "rust_jni_demo")
        write("rust/target/release/$hostLib", "underscore")
        setUp("", crateName = "rust_jni_demo")

        run("processResources").build()

        assertEquals("underscore", resource("$host/$hostLib").readText())
    }

    @Test
    fun libNameOverridesTheLibraryFile() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "custom")
        write("rust/target/release/$hostLib", "custom")
        setUp("""    libName.set("custom")""", crateName = "rust-jni-demo")

        run("processResources").build()

        assertEquals("custom", resource("$host/$hostLib").readText())
    }

    @Test
    fun missingCrossBuildNamesTheTarget() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib")
        setUp("""    targets.put("$crossPlatform", "$crossTriple")""")

        val result = run("processResources").buildAndFail()

        assertTrue(result.output.contains("target '$crossTriple'"), result.output)
    }

    @Test
    fun noBuiltLibraryAtAllFailsTheBuild() {
        // No cdylib, no extraNativeLibs: every Sync source is missing, so the
        // Sync alone would be NO-SOURCE and the jar would ship no library.
        setUp("")

        val result = run("processResources").buildAndFail()

        assertTrue(result.output.contains("Native library not found"), result.output)
        assertTrue(result.output.contains("vespera.autoBuildCargo"), result.output)
        assertFalse(File(dir, "build/resources/main/native").exists())
    }

    /** `tasks.withType<Task> {}` above `vespera {}`: every task is realised before the block runs. */
    private fun setUpEager() {
        write("settings.gradle.kts", "rootProject.name = \"consumer\"\n")
        write(
            "build.gradle.kts",
            """
            plugins {
                java
                id("kr.devfive.vespera-bridge")
            }
            tasks.withType<Task> { }
            vespera {
                crateName.set("demo")
                cargoRoot.set(layout.projectDirectory.dir("rust"))
                bridgeVersion.set("0.0.0-test")
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
            }
            """.trimIndent(),
        )
    }

    @Test
    fun eagerlyRealisedTasksStillBundleTheLibraries() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib", "host")
        write("prebuilt/native/$extraPlatform/libdemo.dylib", "extra")
        setUpEager()

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("host", resource("$host/$hostLib").readText())
        assertEquals("extra", resource("$extraPlatform/libdemo.dylib").readText())
    }

    @Test
    fun eagerlyRealisedVerifyStillFailsOnAMissingLibrary() {
        write("prebuilt/native/$extraPlatform/libdemo.dylib", "extra")
        setUpEager()

        val result = run("processResources").buildAndFail()

        assertTrue(result.output.contains("Native library not found"), result.output)
    }

    /** The README native-jar consumer: `crateName` + `bundleNative = false`, no cargoRoot / targetDir. */
    private fun setUpWithoutCargoRoot(vesperaBlock: String) {
        write("settings.gradle.kts", "rootProject.name = \"consumer\"\n")
        write(
            "build.gradle.kts",
            """
            plugins {
                java
                id("kr.devfive.vespera-bridge")
            }
            vespera {
                crateName.set("my-app")
                bridgeVersion.set("0.0.0-test")
            $vesperaBlock
            }
            tasks.withType<Sync>().configureEach { }
            """.trimIndent(),
        )
    }

    @Test
    fun nativeJarConsumerWithoutCargoRootConfiguresEveryTask() {
        setUpWithoutCargoRoot("    bundleNative.set(false)")

        // `tasks --all` (and IDE sync) realises bundleNativeLib / verifyNativeLibs too.
        val tasks = run("tasks", "--all").build()
        assertTrue(tasks.output.contains("bundleNativeLib"), tasks.output)
        assertTrue(tasks.output.contains("verifyNativeLibs"), tasks.output)

        val resources = run("processResources").build()
        assertNull(resources.task(":bundleNativeLib"))
        assertFalse(File(dir, "build/resources/main/native").exists())
    }

    @Test
    fun bundlingWithoutCargoRootFailsOnlyWhenRun() {
        setUpWithoutCargoRoot("")

        assertTrue(run("tasks", "--all").build().output.contains("bundleNativeLib"))

        val result = run("processResources").buildAndFail()
        assertTrue(result.output.contains("vespera.cargoRoot"), result.output)
        assertTrue(result.output.contains("vespera.targetDir"), result.output)
    }

    @Test
    fun extraNativeLibsWithoutCargoRootBundlesOnlyThePrebuiltLibraries() {
        write("prebuilt/native/$extraPlatform/libmy_app.dylib", "prebuilt")
        setUpWithoutCargoRoot("""    extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))""")

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("prebuilt", resource("$extraPlatform/libmy_app.dylib").readText())
    }

    @Test
    fun emptyExtraNativeLibsWithoutCargoRootFailsTheBuild() {
        File(dir, "prebuilt").mkdirs()
        setUpWithoutCargoRoot("""    extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))""")

        val result = run("processResources").buildAndFail()

        assertTrue(result.output.contains("holds no native/<platform>/<lib> file"), result.output)
        assertFalse(File(dir, "build/resources/main/native").exists())
    }

    /**
     * `targets` without a target base used to be planned and then silently dropped (the
     * prebuilt-only branch returned before checking them): the jar shipped without the
     * cross-built library. The build now fails with the reason.
     */
    @Test
    fun targetsWithoutATargetBaseFailTheBuildInsteadOfBeingDropped() {
        write("prebuilt/native/$extraPlatform/libmy_app.dylib", "prebuilt")
        setUpWithoutCargoRoot(
            """
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
                targets.put("$crossPlatform", "$crossTriple")
            """.trimIndent(),
        )

        val result = run("processResources").buildAndFail()

        assertTrue(
            result.output.contains("vespera.targets needs vespera.cargoRoot or vespera.targetDir"),
            result.output,
        )
        assertTrue(result.output.contains(crossPlatform), result.output)
        assertFalse(File(dir, "build/resources/main/native").exists())
    }

    /** A prebuilt-only consumer: extraNativeLibs and no crateName, so no build is planned at all. */
    @Test
    fun prebuiltOnlyWithoutCrateNameBundlesTheExtraLibraries() {
        write("prebuilt/native/$extraPlatform/libmy_app.dylib", "prebuilt")
        write("settings.gradle.kts", "rootProject.name = \"consumer\"\n")
        write(
            "build.gradle.kts",
            """
            plugins {
                java
                id("kr.devfive.vespera-bridge")
            }
            vespera {
                bridgeVersion.set("0.0.0-test")
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
            }
            """.trimIndent(),
        )

        val result = run("processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome)
        assertEquals("prebuilt", resource("$extraPlatform/libmy_app.dylib").readText())
    }

    @Test
    fun hostKeyMappedToMuslStillBundlesTheHostLibrary() {
        assumeTrue(host == "linux-x86_64", "needs a glibc linux-x86_64 build host")
        write("rust/target/release/libdemo.so", "glibc host")
        write("rust/target/x86_64-unknown-linux-musl/release/libdemo.so", "musl")
        setUp("""    targets.put("linux-x86_64", "x86_64-unknown-linux-musl")""")

        run("processResources").build()

        assertEquals("glibc host", resource("linux-x86_64/libdemo.so").readText())
        assertEquals("musl", resource("linux-x86_64-musl/libdemo.so").readText())
    }

    /**
     * Only the host's folder changes (glibc -> musl, the same library bytes):
     * the folder mapping is a task input, so bundleNativeLib re-runs and the
     * library moves to the new folder instead of staying under the old one.
     */
    @Test
    fun changingOnlyTheHostFolderReBundlesTheLibrary() {
        assumeTrue(hostOs == "linux", "the glibc/musl folder split is linux-only")
        val arch = host.substringAfter('-').removeSuffix("-musl")
        val glibcFolder = "linux-$arch"
        val muslFolder = "$glibcFolder-musl"
        val hostLib = NativePlatform.mapLibraryName("linux", "demo")
        write("rust/target/release/$hostLib", "host")
        setUp("")

        run("-D${NativePlatform.LIBC_PROPERTY}=glibc", "processResources").build()
        assertEquals("host", resource("$glibcFolder/$hostLib").readText())

        val result = run("-D${NativePlatform.LIBC_PROPERTY}=musl", "processResources").build()

        assertEquals(TaskOutcome.SUCCESS, result.task(":bundleNativeLib")?.outcome, result.output)
        assertEquals("host", resource("$muslFolder/$hostLib").readText())
        assertFalse(resource("$glibcFolder/$hostLib").exists(), "the old folder is not kept")
    }

    @Test
    fun cargoBuildIsNeverUpToDate() {
        write("rust/Cargo.toml", "[workspace]\n")
        setUp(
            """
                packageName.set("demo")
                targets.put("$crossPlatform", "$crossTriple")
            """ + markingPrintCommands,
            // A declared output that the stub really writes: without
            // `upToDateWhen { false }` the second run finds it present and
            // inputs unchanged, so it is UP-TO-DATE and the assertion fails.
            extra = """
                tasks.named("cargoBuild") { outputs.file(layout.buildDirectory.file("cargo-marker")) }
            """,
        )

        val first = run("cargoBuild").build()
        val second = run("cargoBuild").build()

        assertTrue(first.output.contains("--target, $crossTriple"), first.output)
        assertEquals(TaskOutcome.SUCCESS, second.task(":cargoBuild")?.outcome, second.output)
    }

    @Test
    fun hyphenatedCrateNameIsThePackageSpec() {
        setUp(printCommands, crateName = "rust-jni-demo")

        val result = run("cargoBuild").build()

        assertTrue(result.output.contains("CMDS=[[cargo, build, -p, rust-jni-demo, --release]]"), result.output)
    }

    @Test
    fun underscoreCrateNameResolvesTheHyphenatedPackageViaCargoMetadata() {
        assumeTrue(cargoAvailable(), "cargo is not on PATH")
        write(
            "rust/Cargo.toml",
            "[package]\nname = \"rust-jni-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n" +
                "[lib]\ncrate-type = [\"cdylib\"]\n",
        )
        write("rust/src/lib.rs", "")
        setUp(printCommands, crateName = "rust_jni_demo")

        val result = run("cargoBuild").build()

        assertTrue(result.output.contains("CMDS=[[cargo, build, -p, rust-jni-demo, --release]]"), result.output)
    }

    @Test
    fun configurationCacheIsStoredAndReused() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "rust_jni_demo")
        write("rust/target/release/$hostLib", "cc")
        write("rust/target/$crossTriple/release/librust_jni_demo.so", "cross")
        write("prebuilt/native/$extraPlatform/librust_jni_demo.dylib", "extra")
        setUp(
            """
                packageName.set("rust-jni-demo")
                autoBuildCargo.set(true)
                extraNativeLibs.set(layout.projectDirectory.dir("prebuilt"))
                targets.put("$crossPlatform", "$crossTriple")
            """,
            crateName = "rust_jni_demo",
            // Untyped stub (no cargo run): a build-script lambda typed against
            // the plugin's CargoBuildTask is not loadable by TestKit's
            // injected-classpath CC serializer.
            extra = """
                tasks.named("cargoBuild") {
                    doFirst { println("CARGO-STUB"); throw StopExecutionException() }
                }
            """,
        )

        val first = run("processResources", "--configuration-cache").build()
        File(dir, "build").deleteRecursively()
        val second = run("processResources", "--configuration-cache").build()

        assertTrue(first.output.contains("Configuration cache entry stored"), first.output)
        assertTrue(second.output.contains("Reusing configuration cache"), second.output)
        assertFalse(second.output.contains("problems were found"), second.output)
        assertTrue(second.output.contains("CARGO-STUB"), second.output)
        assertEquals(TaskOutcome.SUCCESS, second.task(":cargoBuild")?.outcome)
        assertEquals(TaskOutcome.SUCCESS, second.task(":bundleNativeLib")?.outcome)
        assertEquals("cc", resource("$host/$hostLib").readText())
        assertEquals("extra", resource("$extraPlatform/librust_jni_demo.dylib").readText())
    }

    @Test
    fun testResourcesNeitherBundleTheLibraryNorBuildIt() {
        val hostLib = NativePlatform.mapLibraryName(hostOs, "demo")
        write("rust/target/release/$hostLib", "host")
        setUp("")

        val result = run("processTestResources").build()

        assertNull(result.task(":bundleNativeLib"), result.output)
        assertNull(result.task(":verifyNativeLibs"), result.output)
        assertFalse(File(dir, "build/resources/test/native").exists())
    }

    @Test
    fun autoBuildCargoWithoutCargoRootFailsWithAClearMessage() {
        setUp(
            """
                cargoRoot.set(null as org.gradle.api.file.Directory?)
                targetDir.set(layout.projectDirectory.dir("target"))
                autoBuildCargo.set(true)
                packageName.set("demo")
            """,
        )

        val result = run("cargoBuild").buildAndFail()

        assertTrue(result.output.contains("vespera.autoBuildCargo needs vespera.cargoRoot"), result.output)
    }

    @Test
    fun bridgeVersionDefaultsToTheEmbeddedBridgeRelease() {
        val embedded = VesperaBridgePlugin.embeddedBridgeVersion()
        assertNotNull(embedded, "plugin build must embed the bridge version")
        setUp("", bridgeVersion = null)

        val result = run("dependencies", "--configuration", "compileClasspath").build()

        assertTrue(result.output.contains("kr.devfive:vespera-bridge:$embedded"), result.output)
    }

    @Test
    fun explicitBridgeVersionWins() {
        setUp("", bridgeVersion = "9.9.9-pinned")

        val result = run("dependencies", "--configuration", "compileClasspath").build()

        assertTrue(result.output.contains("kr.devfive:vespera-bridge:9.9.9-pinned"), result.output)
    }

    private fun cargoAvailable(): Boolean = try {
        val p = ProcessBuilder("cargo", "--version").redirectErrorStream(true).start()
        p.inputStream.readAllBytes()
        p.waitFor(30, TimeUnit.SECONDS) && p.exitValue() == 0
    } catch (e: Exception) {
        false
    }
}
