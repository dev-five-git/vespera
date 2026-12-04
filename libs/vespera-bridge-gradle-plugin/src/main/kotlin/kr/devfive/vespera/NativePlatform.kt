package kr.devfive.vespera

import java.io.IOException
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Paths

/**
 * Pure platform / Cargo helpers behind [VesperaBridgePlugin], kept free of
 * Gradle types so they are unit-testable.
 */
internal object NativePlatform {
    /** `<os>-<arch>`; only Linux takes the `-musl` libc classifier. */
    private val PLATFORM_KEY = Regex("(windows|macos)-[a-z0-9_]+|linux-[a-z0-9_]+(-musl)?")

    /** Folder classifier of a musl-libc Linux library (`native/linux-<arch>-musl/`). */
    const val MUSL_SUFFIX = "-musl"

    /** System property forcing the host libc (`musl` / `glibc` / `gnu`), as in the bridge. */
    const val LIBC_PROPERTY = "vespera.native.libc"

    /**
     * Map `os.name` to the bridge's `native/<os>-<arch>` OS segment.
     * `darwin` contains `win`, so macOS MUST be tested first (same order as
     * `VesperaNativeLoader`). Any other OS is `linux` only when it says so;
     * FreeBSD, AIX, SunOS... keep their own (sanitized) name, so a Linux
     * library is never bundled or picked for them.
     */
    fun detectOs(osName: String): String {
        val os = osName.lowercase()
        return when {
            "mac" in os || "darwin" in os -> "macos"
            "win" in os -> "windows"
            "linux" in os -> "linux"
            else -> os.filter { it in 'a'..'z' || it in '0'..'9' }.ifEmpty { "unknown" }
        }
    }

    fun detectArch(osArch: String): String {
        val arch = osArch.lowercase()
        return when {
            "amd64" in arch || "x86_64" in arch -> "x86_64"
            "aarch64" in arch || "arm64" in arch -> "aarch64"
            // A 32-bit Linux JVM reports i386/i486/i586/i686; Windows reports x86.
            X86_32_ARCH.matches(arch) -> "x86"
            else -> arch
        }
    }

    /** The 32-bit x86 `os.arch` spellings a Linux JVM reports (Windows reports `x86`). */
    private val X86_32_ARCH = Regex("i[3-6]86")

    /**
     * Whether a Linux process runs on musl libc, with the same probe order as
     * the bridge's `NativePlatformDetector`: the [override] property, then the
     * libc actually mapped into this process (`/proc/self/maps`: musl maps
     * `ld-musl-<arch>.so.1`, glibc `libc.so.6` / `ld-linux*`). Unlike a
     * `/lib/ld-musl-*` existence check it is not fooled by Debian's `musl`
     * package on a glibc host, and unlike `ldd --version` it spawns no
     * process. Without a readable `/proc` it falls back to the loader files:
     * musl iff `/lib/ld-musl-*` exists and no `ld-linux*` does.
     * [selfMaps] returns `null` when unreadable; [listDir] an empty list.
     */
    fun isMusl(
        override: String?,
        selfMaps: () -> List<String>?,
        listDir: (String) -> List<String>,
    ): Boolean {
        when (override?.trim()?.lowercase()) {
            "musl" -> return true
            "glibc", "gnu" -> return false
        }
        selfMaps()?.forEach { line ->
            val file = mappedFileName(line) ?: return@forEach
            if (file.startsWith("ld-musl-") || file.startsWith("libc.musl-")) return true
            if (file.startsWith("libc.so.6") || file.startsWith("libc-2.") || file.startsWith("ld-linux")) {
                return false
            }
        }
        if (listDir("/lib").none { it.startsWith("ld-musl-") }) return false
        return (listDir("/lib") + listDir("/lib64")).none { it.startsWith("ld-linux") }
    }

    /** File name of the path column of a `/proc/self/maps` line, or `null`. */
    fun mappedFileName(line: String): String? {
        val slash = line.indexOf('/')
        if (slash < 0) return null
        val path = line.substring(slash).trim().removeSuffix(" (deleted)")
        return path.substringAfterLast('/').ifEmpty { null }
    }

    /** `<os>-<arch>`, plus [MUSL_SUFFIX] on a musl Linux. */
    fun platformKey(os: String, arch: String, musl: Boolean): String =
        if (os == "linux" && musl) "$os-$arch$MUSL_SUFFIX" else "$os-$arch"

    /** The platform key of the JVM running this code (the Gradle daemon = the build host). */
    fun hostPlatform(): String {
        val os = detectOs(System.getProperty("os.name", ""))
        val arch = detectArch(System.getProperty("os.arch", ""))
        val musl = os == "linux" && isMusl(System.getProperty(LIBC_PROPERTY), ::readSelfMaps, ::listDir)
        return platformKey(os, arch, musl)
    }

    private fun readSelfMaps(): List<String>? = try {
        Files.readAllLines(Paths.get("/proc/self/maps"), StandardCharsets.ISO_8859_1)
    } catch (e: IOException) {
        null
    } catch (e: SecurityException) {
        null
    }

    private fun listDir(dir: String): List<String> = try {
        Files.newDirectoryStream(Paths.get(dir)).use { entries -> entries.map { it.fileName.toString() } }
    } catch (e: IOException) {
        emptyList()
    } catch (e: SecurityException) {
        emptyList()
    }

    /** A musl Rust target triple (`x86_64-unknown-linux-musl`, `armv7-unknown-linux-musleabihf`). */
    fun isMuslTriple(triple: String): Boolean = "-linux-musl" in triple

    /**
     * The `native/<platform>/` folder a `targets` entry is bundled under: the
     * key itself, except that a plain `linux-<arch>` key built for a
     * `*-linux-musl*` triple gets the [MUSL_SUFFIX] the bridge looks for first
     * on a musl JVM (`linux-x86_64` + `x86_64-unknown-linux-musl` →
     * `linux-x86_64-musl`). A `-musl` key with a glibc triple is rejected.
     */
    fun bundlePlatform(key: String, triple: String): String {
        val os = osOfPlatformKey(key)
        val muslKey = key.endsWith(MUSL_SUFFIX)
        require(!muslKey || "-linux-gnu" !in triple) {
            "vespera.targets['$key'] names a musl platform but '$triple' is a glibc target; " +
                "use a *-linux-musl triple or the key '${key.removeSuffix(MUSL_SUFFIX)}'."
        }
        return if (os == "linux" && !muslKey && isMuslTriple(triple)) key + MUSL_SUFFIX else key
    }

    /**
     * File stem of the cdylib Cargo emits for [crateName]: an explicit
     * `[lib] name` ([libName]) wins, otherwise Cargo's default — the package
     * name with every `-` turned into `_` (`rust-jni-demo` → `rust_jni_demo`).
     * A non-blank [libName] with surrounding whitespace is rejected, naming
     * `vespera.libName`: cargo would not match the padded stem, and the file
     * name would carry the spaces.
     */
    fun libraryStem(crateName: String, libName: String? = null): String {
        requireUnpadded("crateName", crateName)
        if (libName.isNullOrBlank()) return crateName.replace('-', '_')
        requireUnpadded("libName", libName)
        return libName
    }

    /**
     * The `cargo build -p` spec when it is known without asking Cargo: an
     * explicit [packageName], or [crateName] itself when it contains a `-`
     * (a hyphenated name can only be the package name). `null` means
     * [crateName] may be the underscore form of a hyphenated package; it is
     * resolved against `cargo metadata` at execution time
     * ([resolvePackageName]). A non-blank [packageName] or [crateName] with
     * surrounding whitespace is rejected, naming its `vespera.*` key: cargo
     * would not match it, and the library lookup would miss it.
     */
    fun knownPackageSpec(crateName: String, packageName: String? = null): String? {
        if (!packageName.isNullOrBlank()) {
            requireUnpadded("packageName", packageName)
            return packageName
        }
        requireUnpadded("crateName", crateName)
        return crateName.takeIf { '-' in it }
    }

    private fun requireUnpadded(key: String, value: String) {
        require(value == value.trim()) {
            "vespera.$key must not have surrounding whitespace (got '$value')."
        }
    }

    /**
     * Pick the Cargo package for [crateName] from
     * `cargo metadata --no-deps --format-version 1` output. A package named
     * exactly [crateName] wins, so a workspace that has both `rust_jni_demo`
     * and `rust-jni-demo` builds the one the user named. Otherwise a
     * `packages[*].name` `n` with `n.replace('-', '_') == crateName` is used
     * (the demo's `rust_jni_demo` resolves to the `rust-jni-demo` package).
     * Only package names count: target (`[[bin]]`, test, ...) and dependency
     * names are ignored. Falls back to [crateName] when there is none, or when
     * the metadata is missing or unparseable.
     */
    fun resolvePackageName(crateName: String, metadataJson: String?): String {
        if (metadataJson.isNullOrBlank()) return crateName
        val root = try {
            groovy.json.JsonSlurper().parseText(metadataJson)
        } catch (e: RuntimeException) {
            return crateName
        }
        val packages = (root as? Map<*, *>)?.get("packages") as? List<*> ?: return crateName
        val names = packages.mapNotNull { (it as? Map<*, *>)?.get("name") as? String }
        return names.firstOrNull { it == crateName }
            ?: names.firstOrNull { it.replace('-', '_') == crateName }
            ?: crateName
    }

    fun mapLibraryName(os: String, name: String): String = when (os) {
        "windows" -> "$name.dll"
        "macos" -> "lib$name.dylib"
        else -> "lib$name.so"
    }

    /**
     * Validate a `targets` key (`<os>-<arch>`, e.g. `linux-aarch64`, or
     * `linux-<arch>-musl`) and return its OS segment, which selects the
     * library file name. [property] names the DSL entry in the error
     * (`vespera.nativeJarPlatforms` validates with the same rules).
     */
    fun osOfPlatformKey(key: String, property: String = "vespera.targets key"): String {
        require(PLATFORM_KEY.matches(key)) {
            "$property '$key' must look like '<os>-<arch>' with os one of " +
                "windows, macos, linux (e.g. 'linux-x86_64', 'macos-aarch64'), or 'linux-<arch>-musl'."
        }
        val arch = key.substringAfter('-').removeSuffix(MUSL_SUFFIX)
        val loaderArch = loaderArch(arch)
        require(loaderArch == arch) {
            "$property '$key': the bridge loader never looks up arch '$arch' (the JVM " +
                "reports it as '$loaderArch'); use '${key.replace(arch, loaderArch)}'."
        }
        // An ABI or libc word (`linux-musl`, `linux-gnu`) passes the alias check above
        // unchanged, and nativeJarPlatforms would package a library under a folder the
        // bridge never reads. Name those first for a clearer message.
        require(arch !in ABI_SEGMENTS) {
            "$property '$key': arch '$arch' is an ABI or libc name, not a CPU arch " +
                "(the -musl suffix selects musl, e.g. 'linux-x86_64-musl')."
        }
        // Any other segment must be a JVM `os.arch` the bridge loader looks up verbatim.
        // The explicit allowlist keeps spellings no JVM reports (`x64`, `unknown`) out.
        require(arch in LOADER_ARCHES) {
            "$property '$key': arch '$arch' is not one the bridge loader looks up " +
                "(allowed: ${LOADER_ARCHES.sorted().joinToString()})."
        }
        return key.substringBefore('-')
    }

    /**
     * Rust target ABI and libc words that are never a JVM `os.arch`.
     */
    private val ABI_SEGMENTS = setOf(
        "musl", "gnu", "gnux32", "gnueabi", "gnueabihf", "musleabi", "musleabihf",
        "msvc", "android", "androideabi", "eabi", "eabihf", "uclibc", "libc",
    )

    /**
     * The JVM `os.arch` values the bridge loader can look up (after
     * [loaderArch]'s aliases): the names `NativePlatformDetector` probes plus the
     * other JVM arches a Linux, Windows or macOS JVM reports. Keep it in step with
     * `NativePlatformDetector` and `BundledNativeIndex`.
     */
    private val LOADER_ARCHES = setOf(
        "x86_64", "aarch64", "x86", "arm", "riscv64", "ppc64le", "ppc64", "s390x",
        "loongarch64", "sparc", "sparcv9", "mips64el", "mips64", "mipsel", "mips",
    )

    /**
     * The arch segment the bridge loader (`NativePlatformDetector`) looks up
     * for a JVM on [arch]: [detectArch]'s aliases (`amd64`, `arm64`), and
     * `arm` for a 32-bit ARM name (`armv7`, `armhf`, ...), which is what the
     * JVM reports as `os.arch` there.
     */
    private fun loaderArch(arch: String): String = when {
        ARM32_ALIAS.matches(arch) -> "arm"
        else -> TRIPLE_ARCH_ALIASES[arch] ?: detectArch(arch)
    }

    private val ARM32_ALIAS = Regex("armv[0-9][a-z0-9_]*|armhf|armel|thumbv7[a-z0-9_]*")

    /**
     * Rust triple arch segments that name the same JVM `os.arch` under another
     * spelling: the 32-bit x86 triples (`i686-pc-windows-msvc`,
     * `i686-unknown-linux-gnu`) build the `x86` JVM arch the bridge probes,
     * `riscv64gc` is the `riscv64` JVM arch, `powerpc64le` the `ppc64le` one,
     * the big-endian `powerpc64` triple the `ppc64` one, and the `sparc64`
     * triple the `sparcv9` one.
     */
    private val TRIPLE_ARCH_ALIASES = mapOf(
        "i386" to "x86",
        "i586" to "x86",
        "i686" to "x86",
        "riscv64gc" to "riscv64",
        "powerpc64" to "ppc64",
        "powerpc64le" to "ppc64le",
        "sparc64" to "sparcv9",
    )

    /**
     * A `targets` entry's Rust triple must build the arch its key names: the
     * key's arch alone is checked by [osOfPlatformKey], so
     * `linux-aarch64 = x86_64-unknown-linux-gnu` would bundle an x86_64 library
     * that the aarch64 JVM loads from `native/linux-aarch64/` and fails on.
     * The key is validated first, so its arch is well formed here.
     */
    private fun requireTripleArch(key: String, triple: String) {
        val keyArch = loaderArch(key.substringAfter('-').removeSuffix(MUSL_SUFFIX))
        val tripleArch = loaderArch(triple.substringBefore('-'))
        require(tripleArch == keyArch) {
            "vespera.targets['$key'] names the Rust target '$triple' (arch '$tripleArch'), but the " +
                "key's arch is '$keyArch'; the library would load on the wrong platform."
        }
    }

    /**
     * The OS segment a Rust [triple] builds for (`<arch>-<vendor>-<os>[-<abi>]`),
     * or `null` for an OS the plugin does not bundle. An Android (Bionic) or
     * OpenHarmony (`ohos`) ABI is not a glibc/musl Linux library, so it is `null`
     * too: bundled as `native/linux-<arch>` it fails to load on the JVM.
     */
    private fun tripleOs(triple: String): String? = when {
        "-linux-android" in triple || "-linux-ohos" in triple -> null
        "-linux" in triple -> "linux"
        "-windows" in triple -> "windows"
        // Only darwin triples: `aarch64-apple-ios` is an iOS build, not a macOS dylib.
        "-darwin" in triple -> "macos"
        else -> null
    }

    /**
     * The same rule as [requireTripleArch] for the OS: `windows-x86_64 =
     * x86_64-unknown-linux-gnu` would write `demo.dll` for a library Cargo
     * builds as `libdemo.so`, and fail with a "not found" error that hides the
     * real cause. The key's OS selects the file name, so the triple must build
     * that OS.
     */
    private fun requireTripleOs(key: String, triple: String) {
        val keyOs = osOfPlatformKey(key)
        val builtOs = tripleOs(triple)
        require(builtOs == keyOs) {
            "vespera.targets['$key'] names the Rust target '$triple' (os '${builtOs ?: "unsupported"}'), " +
                "but the key's os is '$keyOs'; the library file name would not match what Cargo builds."
        }
    }

    /**
     * Map a Cargo profile name to its `target/` output subdirectory.
     * Cargo's built-in `dev` and `test` profiles emit to `debug`, `bench` to
     * `release` (they inherit those directories); every other profile
     * (`release`, or a custom `[profile.X]`) uses its own name verbatim.
     */
    fun profileDir(profile: String): String = when (profile) {
        "dev", "debug", "test" -> "debug"
        "bench" -> "release"
        else -> profile
    }

    /** Profile-aware `cargo build` command, optionally cross-compiling. */
    fun cargoCommand(packageSpec: String, profile: String, triple: String? = null): List<String> {
        val cmd = mutableListOf("cargo", "build", "-p", packageSpec)
        when (profile) {
            "release" -> cmd.add("--release")
            "dev", "debug" -> {} // default profile → target/debug
            else -> { cmd.add("--profile"); cmd.add(profile) }
        }
        if (triple != null) {
            cmd.add("--target")
            cmd.add(triple)
        }
        return cmd
    }

    /**
     * Path of a built cdylib relative to the Cargo target directory: cross
     * builds land under `<triple>/<profileDir>/`, host builds directly under
     * `<profileDir>/`.
     */
    fun cdylibRelativePath(os: String, libStem: String, profile: String, triple: String? = null): String {
        val dir = profileDir(profile)
        val lib = mapLibraryName(os, libStem)
        return if (triple == null) "$dir/$lib" else "$triple/$dir/$lib"
    }

    /**
     * One native build: `platform` is the `native/<platform>/` folder,
     * `triple` the Rust target (`null` = host build).
     */
    data class NativeBuild(val platform: String, val triple: String?, val relativePath: String)

    /**
     * Every library to bundle: each `targets` entry is cross-built into its
     * [bundlePlatform] folder; the host build is added unless a target is
     * already bundled into the host platform's folder (the resolved folder
     * counts, not the key: a host key mapped to a musl triple lands in
     * `<host>-musl` and keeps the host build).
     * [hostPlatform] carries the `-musl` classifier on a musl build host.
     * [libStem] is the library file stem ([libraryStem]).
     */
    fun plannedBuilds(
        hostPlatform: String,
        libStem: String,
        profile: String,
        targets: Map<String, String>,
    ): List<NativeBuild> {
        val builds = targets.toSortedMap().map { (key, triple) ->
            require(triple.isNotEmpty()) {
                "vespera.targets['$key'] must name a Rust target triple (got an empty value)."
            }
            require(triple == triple.trim()) {
                "vespera.targets['$key'] must name a Rust target triple without surrounding whitespace (got '$triple')."
            }
            val platform = bundlePlatform(key, triple)
            requireTripleArch(key, triple)
            requireTripleOs(key, triple)
            NativeBuild(
                platform,
                triple,
                cdylibRelativePath(osOfPlatformKey(key), libStem, profile, triple),
            )
        }
        builds.groupBy { it.platform }.forEach { (platform, same) ->
            require(same.size == 1) {
                "vespera.targets bundle more than one library into native/$platform/: " +
                    same.joinToString { it.triple.orEmpty() }
            }
        }
        // Compare bundle folders, not keys: `targets["linux-x86_64"] = "<musl triple>"`
        // bundles into linux-x86_64-musl, so linux-x86_64 still needs the host build.
        if (builds.any { it.platform == hostPlatform }) return builds
        val host = NativeBuild(
            hostPlatform,
            null,
            cdylibRelativePath(hostPlatform.substringBefore('-'), libStem, profile),
        )
        return listOf(host) + builds
    }
}
