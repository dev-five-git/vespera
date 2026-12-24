package kr.devfive.vespera

import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations
import org.gradle.work.DisableCachingByDefault
import java.io.ByteArrayOutputStream
import javax.inject.Inject

/**
 * Runs one `cargo build` per planned native build (the host build plus each
 * `vespera.targets` cross-build). Never UP-TO-DATE: Cargo's own incremental
 * check is authoritative and cheap, and Gradle cannot see every input Cargo
 * reads (build scripts, path dependencies outside the root, env vars) — so
 * the task declares no file inputs either (fingerprinting the Rust sources
 * would be pure cost).
 */
@DisableCachingByDefault(because = "cargo decides what to rebuild; no file inputs are declared")
abstract class CargoBuildTask : DefaultTask() {
    @get:Inject
    abstract val execOperations: ExecOperations

    /** Directory cargo runs in (the Cargo workspace root). */
    @get:Internal
    abstract val workingDirectory: DirectoryProperty

    /** `vespera.crateName` (package name, or its underscore library form). */
    @get:Input
    abstract val crateName: Property<String>

    /** `vespera.packageName`: explicit `cargo build -p` spec. */
    @get:Input
    @get:Optional
    abstract val packageName: Property<String>

    /** Cargo profile (`release`, `dev`, or a custom profile). */
    @get:Input
    abstract val profile: Property<String>

    /** Rust target triples to build; an empty string is the host build. */
    @get:Input
    abstract val triples: ListProperty<String>

    /** `CARGO_TARGET_DIR` of every build: the directory `bundleNativeLib` reads the library from. */
    @get:Input
    @get:Optional
    abstract val cargoTargetDir: Property<String>

    init {
        outputs.upToDateWhen { false }
    }

    /**
     * The `cargo build -p` spec: `packageName`, a hyphenated `crateName`, or —
     * for an underscore `crateName` — the workspace package whose underscore
     * form it is (`cargo metadata`), else `crateName` unchanged.
     */
    fun resolvePackageSpec(): String {
        val crate = crateName.get()
        NativePlatform.knownPackageSpec(crate, packageName.orNull)?.let { return it }
        return NativePlatform.resolvePackageName(crate, cargoMetadata())
    }

    /** Full command lines, one per build (resolves the package spec). */
    fun plannedCommands(): List<List<String>> {
        val spec = resolvePackageSpec()
        return triples.get().map { triple ->
            NativePlatform.cargoCommand(spec, profile.get(), triple.ifEmpty { null })
        }
    }

    private fun cargoMetadata(): String? = try {
        val out = ByteArrayOutputStream()
        val err = ByteArrayOutputStream()
        // Resolved OUTSIDE the exec lambda: inside it, `workingDirectory` would
        // bind to the ExecSpec's own property (Gradle 9), not this task's.
        val root = workingDirectory.get().asFile
        val result = execOperations.exec {
            workingDir = root
            commandLine("cargo", "metadata", "--no-deps", "--format-version", "1", "--offline")
            standardOutput = out
            errorOutput = err
            isIgnoreExitValue = true
        }
        if (result.exitValue == 0) {
            out.toString(Charsets.UTF_8)
        } else {
            logger.warn("vespera: `cargo metadata` exited with {}; using crateName as the `cargo build -p` spec " +
                "(set vespera.packageName to skip the lookup): {}", result.exitValue, err.toString(Charsets.UTF_8).trim())
            null
        }
    } catch (e: Exception) {
        // Cargo could not be started: `cargo build`, next, fails with what to do about it.
        logger.info("vespera: `cargo metadata` failed ({}); using crateName as the `cargo build -p` spec", e.toString())
        null
    }

    @TaskAction
    fun build() {
        if (!workingDirectory.isPresent) {
            throw GradleException(
                "vespera.autoBuildCargo needs vespera.cargoRoot: the directory `cargo build` runs in " +
                    "(the Cargo workspace or package root). vespera.targetDir only says where the " +
                    "built library is read from.",
            )
        }
        val dir = workingDirectory.get().asFile
        if (!dir.isDirectory) {
            throw GradleException(
                "vespera.cargoRoot ($dir) is not a directory: `cargo build` runs in the Cargo workspace or package root.",
            )
        }
        val targetDir = cargoTargetDir.orNull
        plannedCommands().forEach { cmd ->
            try {
                execOperations.exec {
                    workingDir = dir
                    commandLine(cmd)
                    if (targetDir != null) environment("CARGO_TARGET_DIR", targetDir)
                }
            } catch (e: GradleException) {
                // Without a cause Cargo ran and failed: its own output says why.
                val reason = generateSequence(e.cause) { it.cause }.lastOrNull() ?: throw e
                throw GradleException(
                    "`cargo` could not be started: ${reason.message}\n" +
                        "Install Rust (https://rustup.rs) and make sure that `cargo` is on the PATH Gradle sees: an " +
                        "IDE, or a Gradle daemon started earlier, may still have the old one (`gradlew --stop` ends " +
                        "the daemons). Or build the cdylib yourself and set vespera.autoBuildCargo = false.",
                    e,
                )
            }
        }
    }
}
