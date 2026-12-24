package kr.devfive.vespera

import org.gradle.api.Action
import org.gradle.api.DomainObjectSet
import org.gradle.api.Project
import org.gradle.api.Task
import org.gradle.api.publish.PublishingExtension
import org.gradle.api.publish.maven.MavenPublication
import org.gradle.api.tasks.Sync
import org.gradle.api.tasks.TaskProvider
import org.gradle.jvm.tasks.Jar
import java.io.File

/**
 * Per-platform native jars (`vespera.nativeJarPlatforms`): one classifier jar
 * per platform holding `native/<platform>/` of `vespera.nativeJarsDir`, plus
 * the `vesperaNative` Maven publication when `maven-publish` is applied.
 *
 * Each jar also carries a `<lib>.sha256` digest sidecar per library, written
 * from the bytes being packaged (as `bundleNativeLib` does): a `.sha256` file
 * found in the source directory is never copied, it may describe another build.
 */
internal object NativeJars {
    /** Lifecycle task building every native jar. */
    const val AGGREGATE_TASK = "nativeJars"

    /** Maven publication carrying the native jars as classifier artifacts. */
    const val PUBLICATION = "vesperaNative"

    /** `linux-x86_64-musl` → `stageNativeJarLinuxX86_64Musl`: the staging task behind [taskName]. */
    fun stageTaskName(platform: String): String = "stage" + taskName(platform).replaceFirstChar { it.uppercaseChar() }

    /** `linux-x86_64-musl` → `nativeJarLinuxX86_64Musl`. */
    fun taskName(platform: String): String =
        "nativeJar" + platform.split('-').joinToString("") { part ->
            part.replaceFirstChar { it.uppercaseChar() }
        }

    /**
     * Fail fast when the platform folder of a native jar is missing or lacks
     * the expected library. [dir] / [libFile] are read when the task runs (the
     * doFirst action in `register`), not at configuration.
     */
    fun requireLibrary(platform: String, dir: File?, libFile: String?) {
        requireNotNull(dir) {
            "vespera.nativeJarPlatforms needs vespera.nativeJarsDir (or extraNativeLibs): the " +
                "directory holding native/<platform>/<lib> (for example downloaded CI artifacts)."
        }
        val folder = File(dir, "native/$platform")
        val files = folder.listFiles()?.filter { it.isFile }.orEmpty()
        val present = files.map { it.name }.sorted()
        if (libFile != null) {
            require(libFile in present) {
                "Native jar '$platform': ${File(folder, libFile)} not found" +
                    (if (present.isEmpty()) "" else " (the folder holds $present)") +
                    ". Put the $platform build of the cdylib there before packaging."
            }
        } else {
            require(present.isNotEmpty()) {
                "Native jar '$platform': no library under $folder. Put the $platform build of " +
                    "the cdylib there before packaging."
            }
        }
    }

    /** Run [action] for every platform, now or later; a Groovy `"linux-${arch}"` is a `GString`, not a `String`. */
    private fun forEachPlatform(ext: VesperaBridgeExtension, action: (String) -> Unit) {
        @Suppress("UNCHECKED_CAST")
        (ext.nativeJarPlatforms as DomainObjectSet<Any>).all(Action<Any> { action(toString()) })
    }

    fun register(project: Project, ext: VesperaBridgeExtension) {
        val aggregate = project.tasks.register(AGGREGATE_TASK, Action<Task> {
            group = "vespera"
            description = "Build one native jar per vespera.nativeJarPlatforms entry."
        })
        val sourceDir = ext.nativeJarsDir.orElse(ext.extraNativeLibs)
        val version = project.provider { project.version.toString() }
        val libsDir = project.layout.buildDirectory.dir("libs")

        forEachPlatform(ext) { platform ->
            val os = NativePlatform.osOfPlatformKey(platform, "vespera.nativeJarPlatforms entry")
            // Stage the platform folder and write the digest sidecars there:
            // the jar then packages libraries and sidecars that belong together.
            val stage: TaskProvider<Sync> = project.tasks.register(
                stageTaskName(platform), Sync::class.java, Action<Sync> {
                    description = "Stage native/$platform/ and its digest sidecars for the '$platform' native jar."
                    // Providers only, read when the task runs (configuration-cache
                    // safe): an eager `tasks.withType<Jar> {}` above the
                    // `vespera {}` block realises the jar task before nativeJarsDir /
                    // crateName are set. Without a source directory there is
                    // nothing to copy (an absent provider would fail while Gradle
                    // resolves the copy sources, before requireLibrary could
                    // explain why).
                    from(sourceDir.map { listOf(it) }.orElse(emptyList())) {
                        include("native/$platform/**")
                        // Recomputed below from the staged bytes: a copied sidecar could be stale.
                        exclude("**/*${VesperaBridgePlugin.SIDECAR_SUFFIX}")
                    }
                    into(project.layout.buildDirectory.dir("vespera/native-jars/$platform"))
                    doLast(Action<Task> {
                        VesperaBridgePlugin.writeDigestSidecars(File((this as Sync).destinationDir, "native"))
                    })
                })
            val jar: TaskProvider<Jar> = project.tasks.register(taskName(platform), Jar::class.java, Action<Jar> {
                group = "vespera"
                description = "Package native/$platform/ as the '$platform' native jar."
                archiveBaseName.convention(project.name)
                archiveVersion.convention(version)
                archiveClassifier.set(platform)
                destinationDirectory.convention(libsDir)
                from(stage)
                val dirP = sourceDir.map { it.asFile }
                val libFileP = ext.crateName.zip(ext.libName.orElse("")) { crate, lib ->
                    NativePlatform.mapLibraryName(os, NativePlatform.libraryStem(crate, lib.ifEmpty { null }))
                }
                // The check below depends on the expected file name: without
                // this input a changed crateName / libName would leave the task
                // up to date and keep a jar that lacks the library the
                // application now looks for.
                inputs.property("expectedLibrary", libFileP.orElse(""))
                doFirst(Action<Task> { requireLibrary(platform, dirP.orNull, libFileP.orNull) })
            })
            aggregate.configure(Action<Task> { dependsOn(jar) })
        }

        project.pluginManager.withPlugin("maven-publish") {
            val publishing = project.extensions.getByType(PublishingExtension::class.java)
            forEachPlatform(ext) { platform ->
                val publication = publishing.publications.findByName(PUBLICATION) as MavenPublication?
                    ?: publishing.publications.create(PUBLICATION, MavenPublication::class.java)
                publication.artifact(project.tasks.named(taskName(platform)))
            }
        }
    }
}
