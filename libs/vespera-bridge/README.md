# vespera-bridge

JNI bridge that lets a Java/Spring application embed a Rust [`vespera`](../../) axum router in-process — no TCP, no JSON envelope overhead, raw bytes from end to end.

```xml
<dependency>
  <groupId>kr.devfive</groupId>
  <artifactId>vespera-bridge</artifactId>
  <version>0.11.0</version>
</dependency>
```

```kotlin
dependencies {
    implementation("kr.devfive:vespera-bridge:0.11.0")
}
```

### Version compatibility

- **Bridge ↔ Rust crate:** the `vespera-bridge` version must match the **minor** version of the `vespera` crate your cdylib is built with (bridge `X.Y.z` ↔ `vespera = "X.Y"`). The JNI symbol set and the binary wire format are only guaranteed stable within a minor line. Since 0.6 this is **checked at `VesperaBridge.init`**: the native library reports its crate version (`nativeVersion0`) and a different `major.minor` fails the init with an `IllegalStateException` naming both versions (patch levels may differ). `-Dvespera.native.versionCheck=warn` downgrades the failure to a WARNING, `off` skips the check; a native library built before 0.6 (no version symbol) only logs a WARNING.
- **Spring Boot:** compiled against Spring Boot 4.2 / Spring Framework 7.1; supported on **Spring Boot 3.5.x and 4.x** (Spring Framework 6.2 / 7.x, Jakarta Servlet 6.0+). The Boot 3.5 runtime is verified by the `testBoot3` Gradle task (run automatically after `./gradlew test`), which runs the unit suite against a Spring Boot 3.5 classpath, and in CI also by `testBoot3Oldest`, the same on Spring Boot 3.5.0. Spring Boot ≤ 3.4 / `javax.servlet` is not supported.
- **Java:** 17+.

### Dependencies — Spring is provided by your app

`vespera-bridge` declares **no transitive dependencies** (its POM is empty): Spring Boot, Spring MVC, the servlet and WebSocket APIs, Spring WebFlux / Reactor and SLF4J are compile-only and must come from the application. Every Spring Boot web app already has them through `spring-boot-starter-web` (Boot 3) / `spring-boot-starter-webmvc` (Boot 4), so nothing changes there. The proxy autoconfiguration only activates in a servlet web application with Spring MVC on the classpath (`@ConditionalOnClass` + `@ConditionalOnWebApplication(type = SERVLET)`); the core configuration (`VesperaClient`, `vespera.bridge.native.*`, `library-name`, `shutdown-on-close`) applies in every Spring Boot app, including `web-application-type=none`; the WebFlux proxy counterpart only in a reactive web application with WebFlux on the classpath (see [WebFlux](#webflux)), and the non-Spring API (`VesperaBridge` dispatch / `encodeRequest` / `decodeResponse`) runs with no Spring jars at all.

Kotlin is optional too: the [Kotlin extensions](#kotlin) ship inside the same JAR, but `kotlin-stdlib` and `kotlinx-coroutines-core` are compile-only — Java applications never load a Kotlin class.

> Up to and including 0.5.0 the bridge exported `spring-boot-starter-web` and `jackson-databind` as `api` dependencies. If your build relied on getting either of them transitively from the bridge, declare it yourself.

### One-line setup via the Gradle plugin (recommended)

For Spring Boot apps the [`kr.devfive.vespera-bridge`](../vespera-bridge-gradle-plugin/) Gradle plugin replaces the ~22 lines of native-library-bundling boilerplate with a 5-line `vespera { ... }` block:

```kotlin
plugins {
    id("kr.devfive.vespera-bridge") version "0.11.0"
}

vespera {
    crateName.set("my-rust-lib")   // Cargo package name, or its underscore form "my_rust_lib"
    cargoRoot.set(rootProject.layout.projectDirectory.dir("../.."))
    // bridgeVersion defaults to the vespera-bridge release this plugin version was built with;
    // set it only to pin a different bridge:  bridgeVersion.set("0.11.0")
}
```

- **`crateName`** — the Cargo package (`my-rust-lib`) or its underscore library form (`my_rust_lib`). The bundled file follows Cargo's naming: `-` becomes `_` (`my_rust_lib.dll` / `libmy_rust_lib.so` / `libmy_rust_lib.dylib`).
- **`packageName`** (optional) — the package passed to `cargo build -p` by `cargoBuild`. When unset, a hyphenated `crateName` is used as is; an underscore `crateName` is matched against `cargo metadata --no-deps` (e.g. `rust_jni_demo` → package `rust-jni-demo`), falling back to `crateName`.
- **`libName`** (optional) — the library file stem when `Cargo.toml` sets a custom `[lib] name`.
- **`bridgeVersion`** (optional) — defaults to the matching `kr.devfive:vespera-bridge` release; an explicit value wins.
- **`cargoSourceRoots`** is deprecated and ignored: `cargoBuild` is never `UP-TO-DATE` (Cargo's incremental check decides), so it no longer fingerprints Rust sources as Gradle inputs.
- The plugin needs Gradle 8.4 or later (Kotlin or Groovy DSL) and is configuration-cache compatible.
- An `expand` or `filter` for the whole `processResources` task rewrites the library too. Limit it to your own files: `filesMatching("application*.yml") { expand(...) }`.

The plugin auto-wires `bundleNativeLib` (cdylib → `resources/native/<os>-<arch>/`), `processResources` dependency, and the `vespera-bridge` `implementation` dependency.  See [`examples/rust-jni-demo/java/demo-app/build.gradle.kts`](../../examples/rust-jni-demo/java/demo-app/build.gradle.kts) for a real working example (the demo dogfoods the plugin end-to-end with a 1 MiB SHA256-verified bidirectional streaming round-trip).

#### Multi-platform jars

The plugin bundles the host build by default. To ship one jar for several platforms, cross-build extra Rust targets and/or merge libraries built elsewhere (e.g. CI artifacts):

```kotlin
vespera {
    // ...
    autoBuildCargo.set(true)                 // cargoBuild runs one `cargo build --target <triple>` per entry, plus the host build unless a target bundles into the host folder
    targets.put("linux-aarch64", "aarch64-unknown-linux-gnu")
    targets.put("macos-aarch64", "aarch64-apple-darwin")
    extraNativeLibs.set(layout.projectDirectory.dir("prebuilt")) // prebuilt/native/<os>-<arch>/<lib>
}
```

Each `targets` key is a bridge platform (`<os>-<arch>`, os `windows` / `macos` / `linux`); its library is read from `<targetDir>/<triple>/<profile output dir>/` (the profile's output directory: `dev` / `test` → `debug`, `bench` → `release`, any other profile → its own name) and bundled under `native/<os>-<arch>/` with that platform's file name (`.dll` / `lib*.dylib` / `lib*.so`). A plain `linux-<arch>` key built for a `*-linux-musl*` triple is bundled under `native/linux-<arch>-musl/` (where the bridge looks first on a musl JVM); `linux-<arch>-musl` keys are accepted too, so one jar can carry both builds, e.g. `targets.put("linux-x86_64-musl", "x86_64-unknown-linux-musl")` next to the glibc host build. A target bundled into the host platform's folder replaces the host build (on an Alpine build host the host platform is `linux-<arch>-musl`); the resolved folder counts, not the key, so `targets.put("linux-x86_64", "x86_64-unknown-linux-musl")` on a glibc `linux-x86_64` host keeps the host build in `native/linux-x86_64/` next to `native/linux-x86_64-musl/`. The cross toolchain/linker must already be installed. `bundleNativeLib` depends on `verifyNativeLibs`, which fails the build with `Native library not found` when an expected library was not built (also when none was; set `vespera.autoBuildCargo = true` or build it first); with `bundleNative = false` neither task runs. Everything under `extraNativeLibs/native/` is merged in; a locally built library wins over a prebuilt one with the same path. With neither `cargoRoot` nor `targetDir` set, only the `extraNativeLibs` libraries are bundled (no local build is expected; `verifyNativeLibs` fails when that folder holds none); `bundleNative = false` bundles none of them either. `cargoBuild` is never `UP-TO-DATE` (Cargo's own incremental check decides) and declares no file inputs; it builds into `targetDir` (default `<cargoRoot>/target`), where `bundleNativeLib` reads, also when `CARGO_TARGET_DIR` or a Cargo config names another directory.

#### Per-platform native jars (publish once per platform, consume one)

Vespera has no prebuilt native library of its own — the cdylib is **your** app — so instead of one fat jar you can publish one small classifier jar per platform and let each deployment pull only its own. Build the cdylib on a CI matrix (one native runner per platform), merge the artifacts into `prebuilt/native/<platform>/<lib>`, and package them from a dedicated Gradle project:

```kotlin
// myapp-native/build.gradle.kts
plugins {
    `maven-publish`
    id("kr.devfive.vespera-bridge") version "0.11.0"
}
group = "com.acme"
version = "0.1.0"

vespera {
    crateName.set("my-app")
    bundleNative.set(false)    // nothing is built or bundled locally
    nativeJarsDir.set(rootProject.layout.projectDirectory.dir("prebuilt")) // default: extraNativeLibs
    nativeJarPlatforms.addAll(listOf(
        "linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-aarch64", "windows-x86_64",
    ))
}
```

- One `nativeJar<Platform>` task per entry (`nativeJarLinuxX86_64`, `nativeJarLinuxX86_64Musl`, …; lifecycle task `nativeJars`) writes `build/libs/myapp-native-0.1.0-<platform>.jar` containing exactly `native/<platform>/<lib>`; it fails with the missing path when that platform's library is absent. Platforms are bridge platform keys (`<os>-<arch>`, `linux-<arch>-musl`).
- With `maven-publish` applied, the jars are the classifier artifacts of a `vesperaNative` publication (artifactId = project name, `pom` packaging, no main jar): `./gradlew publishVesperaNativePublicationTo<Repo>Repository`. Rename it with `publishing.publications.named<MavenPublication>("vesperaNative") { artifactId = "..." }`. **Use a dedicated project, or rename it:** in a project that also publishes its own component (`from(components["java"])`) both publications would share `group:project:version` and overwrite each other — the `pom`-packaging native POM can replace the real one. With the vanniktech Maven Central plugin the publication is signed and uploaded with the others.
- **Consumers** keep the plugin (for the `vespera-bridge` dependency) with `bundleNative.set(false)` and add the platforms they deploy to — the bridge loads the host's from whichever jar carries it:

  ```kotlin
  vespera { crateName.set("my-app"); bundleNative.set(false) }
  dependencies {
      runtimeOnly("com.acme:myapp-native:0.1.0:linux-x86_64")   // production image
      runtimeOnly("com.acme:myapp-native:0.1.0:macos-aarch64")  // developer laptops
  }
  ```

A ready-to-copy GitHub Actions workflow (matrix: Linux x86_64/aarch64, macOS x86_64/aarch64, Windows x86_64 → merge → `nativeJars` → publish on tags) lives at [`.github/workflow-templates/vespera-native-jars.yml`](../../.github/workflow-templates/vespera-native-jars.yml); set `GRADLE_ROOT_DIR` (the directory with `gradlew` / `settings.gradle(.kts)`, default the repository root — `prebuilt/` is created there) and `GRADLE_PROJECT_DIR` (the project applying the plugin) when your Gradle build lives in a subdirectory.

## Two-line integration

```java
@SpringBootApplication
public class MyApp {
    public static void main(String[] args) {
        VesperaBridge.init("my_rust_lib");      // ← loads cdylib (bundled or system)
        SpringApplication.run(MyApp.class, args);
    }
}
```

> Do **not** add `com.devfive.vespera.bridge` to `@ComponentScan`. Everything
> here is registered by autoconfiguration (see below). Component-scanning the
> package instead picks `VesperaProxyController` up as a plain
> `@RestController` — it declares several constructors and no default one, so
> the context fails to start, and the scanned bean would also ignore
> `vespera.bridge.controller-enabled` and every `@ConditionalOnMissingBean`
> override documented under [Customization](#customization).

`VesperaProxyController` is **autoconfigured** (via Spring Boot `AutoConfiguration.imports`) and forwards every HTTP request to Rust.  You write zero controller code on the Java side, **zero `application.yml` config**, and **zero `import` lines** beyond the Spring Boot starter — the routes published in vespera's generated `openapi.json` are reachable at the same URLs through Spring.

## Zero-config defaults

Out of the box the autoconfigure module wires up:

| Concern | Default | Override |
|---|---|---|
| **App selection** | Read `X-Vespera-App` request header; absent → default app. **Client-controlled — restrict it with `vespera.bridge.exposed-apps`** (see [Multi-app routing → Security](#security-the-app-header-is-client-controlled)) | Properties `vespera.bridge.app-header` / `vespera.bridge.exposed-apps`, or custom [`AppNameResolver`](src/main/java/com/devfive/vespera/bridge/AppNameResolver.java) bean |
| **Dispatch mode** | [`SmartDispatchModeResolver`](src/main/java/com/devfive/vespera/bridge/SmartDispatchModeResolver.java) since 0.2.0 — picks per request: a request whose `Accept` asks for an event stream / NDJSON streams (`STREAMING` when it is bodyless or fits the SYNC gate, else `BIDIRECTIONAL_STREAMING`); otherwise [`DIRECT`](src/main/java/com/devfive/vespera/bridge/DispatchMode.java) (pooled direct buffers, no JNI array copies) for small/bodyless safe requests (GET/HEAD/OPTIONS with Content-Length ≤ 1 MiB, or provably bodyless — a chunked or still-open HTTP/2 GET streams) ~2.2 µs (response-only `STREAMING` on a virtual thread); `DIRECT` too for small unsafe requests (POST/PUT/PATCH/DELETE ≤ 256 KiB) since 0.10.0 — the pooled path runs the handler exactly once for any method (an overflow is fetched or streamed from the native stash; `SYNC`, heap-buffered ~3.2 µs, on a virtual thread); `BIDIRECTIONAL_STREAMING` for the rest ~24.1 µs | Property `vespera.bridge.dispatch-mode: bidirectional-streaming` (opt out, restore pre-0.2.0 default), or custom [`DispatchModeResolver`](src/main/java/com/devfive/vespera/bridge/DispatchModeResolver.java) bean |
| **URL pattern** | Single `@RequestMapping("/**")` catch-all — every vespera router URL exactly mirrors the published OpenAPI path | Properties `vespera.bridge.include-patterns` / `vespera.bridge.exclude-patterns` (see [Proxied paths](#proxied-paths-include--exclude-patterns)), or `vespera.bridge.controller-enabled: false` and your own controller |
| **Body handling** | Servlet `InputStream` straight through to Rust (no buffering) for `BIDIRECTIONAL_STREAMING`; read fully (capped by `max-buffered-request-bytes`) for `SYNC` / `ASYNC` / `DIRECT` / response-only `STREAMING` | (encoded by the chosen `DispatchMode`) |
| **WebSockets** | The WebSocket routes of the Rust app, for a library built with the `ws` feature; only pages of the server itself may open one (see [WebSockets](#websockets)) | Properties `vespera.bridge.websocket.allowed-origins` / `vespera.bridge.websocket.enabled` |
| **Programmatic client** | A [`VesperaClient`](src/main/java/com/devfive/vespera/bridge/VesperaClient.java) bean for the default app (see [Programmatic client](#programmatic-client-vesperaclient)), also with `controller-enabled: false` and in non-web applications (`spring.main.web-application-type=none`) | Your own `VesperaClient` bean (e.g. `VesperaClient.create().forApp("admin")`) |

Why `smart` as the default mode (since 0.2.0)? Measured on a small `GET /health` round-trip through the real JNI boundary the cheapest safe path per request is 7–11× cheaper than unconditional streaming:

| Request shape | Mode | ns/round-trip |
|---|---|---|
| Small/bodyless + safe (GET/HEAD/OPTIONS, Content-Length ≤ 1 MiB or provably bodyless) | `DIRECT` (`STREAMING` on a virtual thread) | ~2,200 (~7,700) |
| Small (≤ 256 KiB Content-Length, or provably bodyless) + unsafe (POST/PUT/PATCH/DELETE) | `DIRECT` since 0.10.0 (`SYNC` on a virtual thread) | ~2,200 (`SYNC` ~3,200) |
| Large or unknown-length body | `BIDIRECTIONAL_STREAMING` | ~24,100 |

Trade-offs the new default makes on your behalf:

- **DIRECT** writes the wire response straight into a pooled direct `ByteBuffer` (per-thread: 16 KiB response / 8 KiB request buffers growing to `vespera.direct.maxBufferBytes`, default 4 MiB, and decaying back when requests stop needing them). A response larger than the pooled buffer is kept natively and copied into a bigger buffer (or, beyond the cap and for `text/event-stream`, streamed) — the Rust handler runs once. Requests that `Accept` an event stream / NDJSON are streamed from the start.
- **SYNC** fully buffers the response on the JVM heap. The 256 KiB request-size gate keeps the response size reasonable for JSON-RPC-shaped traffic; large or unknown-length bodies still stream.
- **`BIDIRECTIONAL_STREAMING`** is unchanged for large/unknown-length bodies — multi-GB upload + multi-GB download still runs chunk-bounded: about `chunkBytes x (slots + 1)` resident per stream (slots = `channelCapacity`, capped at 64 MiB / `chunkBytes` — see [Streaming tuning](#streaming-tuning)), ~1.25 MiB with the defaults (256 KiB x 5).

The Spring endpoints **always** mirror vespera's `openapi.json` — `smart` picks the JNI path per request without any URL prefix or path-based heuristic that could diverge from the Rust router's view of the world.

Restore the pre-0.2.0 default (every request that may carry a body streams both ways, ~24 µs per round-trip uniform) with:

```yaml
vespera:
  bridge:
    dispatch-mode: bidirectional-streaming
```

## Customization

All defaults are individually replaceable.  Start with properties for minor tweaks, drop in a `@Bean` for serious behavior changes, or disable the autoconfigured controller entirely.

### 1. Tweak via `application.yml`

```yaml
vespera:
  bridge:
    app-header: X-My-App        # change the header that selects the app
    exposed-apps: [admin]       # apps the (client-controlled) app header may select
    controller-enabled: true     # set false to disable our controller
    include-patterns: ["/**"]    # paths the proxy serves (default /**), see "Proxied paths"
    exclude-patterns: []         # paths left to Spring MVC, e.g. ["/assets/**", "/*.html"]
    cors: rust                   # rust (default) | spring — who answers CORS, see "CORS"
    direct-retry-on-overflow: true # set false to avoid DIRECT retry double-execution
    forward-principal: true      # forward the authenticated principal to Rust, see "Forwarded principal"
    multipart-passthrough: true  # proxied multipart bodies reach Rust raw, see "Multipart uploads"
    fast-handler-adapter: true   # call the proxy method without RequestMappingHandlerAdapter where provably equivalent (exact controller, built-in resolver, no @ModelAttribute advice, default adapter settings)
    # container-compression: true # unset = follows server.compression.enabled; set true when the container compresses on its own (WAR): large DIRECT bodies then skip the direct-ByteBuffer write, which Tomcat's gzip filter would copy chunk by chunk into fresh arrays
    clear-threadlocals-after-request: false # clear per-thread direct buffers after every request (a filter; WAR redeploys)
    websocket:
      enabled: true              # serve the app's WebSocket routes, see "WebSockets"
      allowed-origins: []        # pages of other origins that may open one ("*" = all)
    reactive-poll-first: false   # WebFlux: the event loop answers a handler that never waits itself; read "WebFlux" before you turn it on
    max-buffered-request-bytes: 67108864 # default 64 MiB; 0 = no configured cap (unknown-length bodies still bounded at 64 MiB, see below)
    max-buffered-response-bytes: 67108864 # SYNC/ASYNC response cap → 500 (default 64 MiB; 0 = unlimited)
    native:                      # Rust-side knobs, applied before the first dispatch
      max-request-bytes: 67108864           # buffered request cap → 413 (0 = unlimited)
      max-streaming-request-bytes: 0        # streamed upload cap → 413 (0 = unlimited, default)
      max-buffered-response-bytes: 268435456 # overrides the forwarded max-buffered-response-bytes
      dispatch-timeout: 30s                 # deadline → 504 (default: disabled); see below
      async-max-in-flight: 4096             # dispatchAsync concurrency cap → 503
      max-request-producers: 256            # concurrent bidirectional upload producers (0 = unlimited)
      streaming-inline-pulls: 3             # inline request-body reads before the upload producer (0 = off; see the caveat)
      direct-stash-max-entries: 4096        # DIRECT overflow stash: responses kept for a fetch
      direct-stash-max-bytes: 268435456     # ... and their bytes (default 4 x the native response cap)
      direct-stash-ttl: 30s                 # ... and how long an unredeemed one is kept
      default-json-content-type: false      # untyped request body NOT given application/json (default true); see "Spring Security"
      worker-threads: 8                     # shared Tokio runtime workers (default: CPUs)
      max-blocking-threads: 512             # shared runtime blocking pool
```

`vespera.bridge.native.*` is forwarded to the `VesperaBridge.configure*`
methods during context startup, before the proxy serves a request. Unset keys
keep the native default (or the `vespera.limits.*` / `vespera.dispatch.*` /
`vespera.async.*` / `vespera.runtime.*` / `vespera.streaming.*` /
`vespera.request.*` system properties and their `VESPERA_*`
environment variables). A value that arrives after the setting was fixed is
logged and ignored — after the first native dispatch, and also when a system
property already fixed it at `init` (see below).

Precedence for every native knob (first hit wins, then process-fixed):
**programmatic `VesperaBridge.configure*` / `vespera.bridge.native.*`** &gt;
**system property** &gt; **`VESPERA_*` environment variable** &gt; built-in
default — as long as the programmatic / Spring value is set **before the
library loads**. `VesperaBridge.init(...)` hands every knob to Rust right after
loading the library: the pending programmatic value, else the system property.
A knob whose system property is set is therefore fixed at `init`, and a later
`configure*` call or `vespera.bridge.native.*` value for it is logged and
ignored even though nothing has been dispatched yet. With the two-line
integration (`init` in `main`, then `SpringApplication.run`) a
`-Dvespera.limits.maxRequestBytes=...` thus beats
`vespera.bridge.native.max-request-bytes`; let Spring load the library
(`vespera.bridge.library-name`) or call `configure*` before `init` for the
documented order. Knobs without a system property stay open until the first
dispatch (the autoconfiguration applies its values during context startup). A
programmatic value equal to a knob's "unset" sentinel — `<= 0` for
`worker-threads` / `max-blocking-threads`, `< 0` for the limits, timeout and
async cap — is ignored and never shadows the system property or environment
variable (e.g. `configureRuntime(8, 0)` keeps
`-Dvespera.runtime.maxBlockingThreads`). Spring's `vespera.bridge.native.*`
binding does not share that sentinel: a negative value, and `0` for
`worker-threads` / `max-blocking-threads`, fails with an
`IllegalArgumentException` at startup.

`vespera.bridge.native.*` is forwarded in every Spring Boot application,
including non-web ones (`spring.main.web-application-type=none`), by
`VesperaBridgeCoreAutoConfiguration`. That configuration has no web
condition.

> **Cron jobs fix the runtime size at `init`.** When the Rust library has
> `#[vespera::cron]` jobs, `VesperaBridge.init(...)` starts the shared Tokio
> runtime right after loading, so the jobs run without waiting for a first
> request. If you call `init` yourself **before** `SpringApplication.run`, the
> runtime is built before Spring can forward
> `vespera.bridge.native.worker-threads` / `max-blocking-threads`. Those two
> values are then logged and ignored. Either let Spring load the library
> (`vespera.bridge.library-name`, which applies `vespera.bridge.native.*`
> first), or call `VesperaBridge.configureRuntime(workers, maxBlocking)` (or
> set `-Dvespera.runtime.workerThreads` / `-Dvespera.runtime.maxBlockingThreads`)
> before `init`.

`dispatch-timeout` bounds the **whole dispatch** (handler + body) for the
buffered modes (`SYNC`, `ASYNC`, `DIRECT`) — expiry answers `504`. For the
streaming modes (`STREAMING`, `BIDIRECTIONAL_STREAMING`) it bounds only the
**time to the response header**: a handler that has not produced its header in
time answers `504`; once the header is committed the body streams without a
total deadline, so a long download that keeps making progress is never cut off.

A DIRECT response that overflows the pooled buffer is **kept on the Rust side**
(the overflow stash) and fetched into a grown buffer — the handler runs once.
A response beyond the pool cap (`vespera.direct.maxBufferBytes`) or a
`text/event-stream` response is streamed to the client from the stash instead.
`vespera.bridge.direct-retry-on-overflow` (default `true`) now only matters when
the stash cannot be used (a re-dispatch); when `false` that case raises the
`BufferTooSmallException` path in the proxy (HTTP 500 with the generic body
`vespera dispatch failed`; the required size is logged at WARN).

`vespera.bridge.max-buffered-request-bytes` defaults to 64 MiB (`0` removes
the configured cap, but a body of unknown length is still bounded at 64 MiB
and a declared length above the single-array ceiling is refused with `413`),
matching the Rust-side `VESPERA_MAX_REQUEST_BYTES` default.  The
proxy rejects SYNC/ASYNC/DIRECT/STREAMING requests whose buffered body exceeds
the cap with HTTP 413.  Bidirectional
streaming is exempt and remains the path for large or unknown-size uploads.

`vespera.bridge.max-buffered-response-bytes` (default 64 MiB, `0` = unlimited)
bounds the response bodies the heap-buffered `SYNC` / `ASYNC` paths hold, and what
`DIRECT` holds of a response that does not fit its pooled buffer. It is
**forwarded to the native buffered-response cap** during context startup (unless
`vespera.bridge.native.max-buffered-response-bytes`,
`-Dvespera.limits.maxBufferedResponseBytes` or
`VESPERA_MAX_BUFFERED_RESPONSE_BYTES` sets that cap explicitly), so Rust stops
collecting an oversized response before it is allocated on either heap and
answers **`500`** — a server-side limit on what the handler produced, not the
request-size status `413`. When the native cap could not be aligned (the
library dispatched before the context started, or a controller built by hand),
the proxy keeps a post-dispatch check with the same `500`. Use a streaming mode
for large downloads.

A native `0` (`vespera.bridge.native.max-buffered-response-bytes: 0`, or
`VESPERA_MAX_BUFFERED_RESPONSE_BYTES=0`) lifts only the Rust-side cap. The
Spring proxy's own `SYNC` / `ASYNC` check keeps reading
`vespera.bridge.max-buffered-response-bytes` (64 MiB by default), so set that
property to `0` as well for unlimited buffered responses.

#### Proxied paths (include / exclude patterns)

By default the proxy is a `/**` catch-all: more specific Spring MVC handlers
(your `@RestController`s, `/error`, Actuator) still win, but everything else —
including what Spring Boot would otherwise serve from `classpath:/static/` —
goes to Rust. Narrow it with Spring
[`PathPattern`](https://docs.spring.io/spring-framework/reference/web/webmvc/mvc-controller/ann-requestmapping.html#mvc-ann-requestmapping-uri-templates)
patterns, matched against the path within the application (context path and a
prefix `DispatcherServlet` mapping removed):

```yaml
vespera:
  bridge:
    include-patterns: ["/api/**", "/health"]   # default ["/**"]
    exclude-patterns: ["/api/internal/**"]      # default []
```

A path outside `include-patterns`, or matching an `exclude-patterns` entry, is
**not mapped to the proxy at all**: Spring MVC carries on with its other handler
mappings — other controllers, static resources, and finally its own `404` —
exactly as if the proxy did not exist. With `cors=rust`, preflights for those
paths are left to Spring too. An invalid pattern fails startup. A set
`include-patterns` with no non-blank entry (for example `${PROXY_INCLUDE:}` with the
variable unset, or `include-patterns: [""]`) fails startup too: it never silently
becomes `/**`. Leave the property unset to proxy the whole URL space. Blank
`exclude-patterns` entries are ignored, since an empty exclusion removes nothing. With the
defaults the proxy's `@RequestMapping("/**")` is left untouched; otherwise
`VesperaProxyPathMappings` re-registers it with the include patterns plus an
exclusion condition once the context's singletons are initialised. With springdoc's Swagger UI configured, its paths are excluded implicitly (see [springdoc-openapi](#springdoc-openapi-swagger-ui)).

#### IDE support

The JAR ships `META-INF/spring-configuration-metadata.json`, so IntelliJ IDEA
and the Spring Tools for VS Code / Eclipse complete and document every
`vespera.bridge.*` key (plus `management.health.vespera.enabled`) and offer the
values of `dispatch-mode`, `cors` and `springdoc.mode`.

### 2. Custom app-selection strategy

Resolve the app name however you like — URL path segment, subdomain, JWT claim, …

```java
@Bean
public AppNameResolver myAppResolver() {
    // Example: app name comes from the FIRST path segment.  The proxy
    // forwards the full application path (no prefix stripping), so the
    // Rust app routes it as-is:
    //   /admin/dashboard  →  app "admin", path "/admin/dashboard"
    //   /public/info      →  app "public", path "/public/info"
    return request -> {
        String uri = request.getRequestURI();
        if (uri.startsWith("/admin/")) return "admin";
        if (uri.startsWith("/public/")) return "public";
        return null;   // default app
    };
}
```

Spring autoconfigure's `@ConditionalOnMissingBean` automatically disables `HeaderAppNameResolver` when you supply your own bean — no further config needed.

### 3. Custom dispatch-mode policy

Pick `SYNC` for tiny JSON RPC, `BIDIRECTIONAL_STREAMING` for everything else:

```java
@Bean
public DispatchModeResolver myModeResolver() {
    return request -> {
        long contentLength = request.getContentLengthLong();
        if (contentLength >= 0 && contentLength < 4096
            && "application/json".equals(request.getContentType())) {
            return DispatchMode.SYNC;
        }
        return DispatchMode.BIDIRECTIONAL_STREAMING;
    };
}
```

### 4. BYO controller

Disable our controller entirely and route however you want.  The `VesperaBridge` native methods remain available for direct use:

```yaml
vespera:
  bridge:
    controller-enabled: false
```

```java
@RestController
public class MyController {
    @PostMapping("/api/admin/{path}")
    public ResponseEntity<?> adminRoute(@PathVariable String path, @RequestBody byte[] body) {
        byte[] wire = VesperaBridge.encodeRequest(
            "admin",                          // ← explicit app name
            "POST", "/" + path, null,
            Map.of("content-type", "application/json"),
            body);
        byte[] resp = VesperaBridge.dispatchBytes(wire);
        DecodedResponse d = VesperaBridge.decodeResponse(resp);
        return ResponseEntity.status(d.status()).body(d.bodyBytes());
    }
}
```

### 5. Custom async response executor

The ASYNC proxy path completes the native dispatch future from a Rust/Tokio
worker thread, then parses the wire response on a JVM-managed executor.  The
default bean is `vesperaBridgeAsyncResponseExecutor`, a small bounded daemon
pool (`vespera.bridge.async-pool-size`) wrapped in `VesperaAsyncResponseExecutor`.
The wrapper is deliberately **not** an `Executor` bean, so Spring Boot still
creates its `applicationTaskExecutor` (Boot backs off as soon as any `Executor`
bean exists).  Replace that bean by name to use an application executor:

```java
@Bean("vesperaBridgeAsyncResponseExecutor")
public VesperaAsyncResponseExecutor vesperaBridgeAsyncResponseExecutor() {
    return VesperaAsyncResponseExecutor.of(Executors.newFixedThreadPool(4));
}
```

Admission happens before Rust runs: when the default bounded pool has no room
(max threads + queue capacity are taken), an ASYNC request is answered `503`
(`vespera: async response executor saturated`) without calling the handler, so
a refused request never leaves a side effect behind. A `ThreadPoolExecutor`
with a bounded queue gets that capacity as its admission limit; any other
executor has none, and if it refuses a completion the response is built on the
completing thread instead of being dropped.

An executor that **silently drops** a task (a `ThreadPoolExecutor` with
`DiscardPolicy` / `DiscardOldestPolicy`) never builds the completed response,
so such a completion is answered only by Spring's async timeout (a `503` saying the dispatch
timed out). That relies on a finite `spring.mvc.async.request-timeout`: the timeout ends the
request and returns its admitted permit, so later requests are not refused. With no timeout
(`spring.mvc.async.request-timeout=-1`) nothing ends the discarded request, the request hangs,
and its permit stays held, so repeated discards fill the admission gate and later requests get
`503`. Either way the discarded response is never delivered; prefer `AbortPolicy` or
`CallerRunsPolicy` on the wrapped pool.

A plain `Executor` bean under that name is still accepted, but then Boot does
not create `applicationTaskExecutor`.

## WebFlux

Spring WebFlux applications (reactor-netty, or any reactive server) get a non-blocking proxy instead of `VesperaProxyController`. Add the bridge to an app that has `spring-boot-starter-webflux`, call `VesperaBridge.init(...)` or set `vespera.bridge.library-name`, and that is all. `VesperaBridgeReactiveAutoConfiguration` activates only with `@ConditionalOnWebApplication(type = REACTIVE)` and only when `DispatcherHandler` and Reactor are on the classpath. The servlet autoconfiguration stays `SERVLET`-only, so a given app gets exactly one of the two proxies. WebFlux and Reactor are **compile-only** dependencies of the bridge, so they never reach a servlet or plain-Java consumer transitively. The build's `verifyPublishedPom` check fails if the published POM or Gradle module metadata declares any dependency.

```java
VesperaBridge.init("my_rust_lib");                          // or vespera.bridge.library-name
SpringApplication.run(ReactiveApplication.class, args);     // spring-boot-starter-webflux
```

**Autoconfigured beans** (each `@ConditionalOnMissingBean`, so any of them can be replaced):

| Bean | Default | Role |
|---|---|---|
| `ReactiveAppNameResolver` | `ReactiveHeaderAppNameResolver(vespera.bridge.app-header, vespera.bridge.exposed-apps)` | Picks the app per exchange. It uses the same allowlist and one-time WARN as the servlet `HeaderAppNameResolver`, and the selection header is never forwarded. |
| `ReactivePrincipalResolver` | `ExchangePrincipalResolver`, or `ReactivePrincipalResolver.none()` when `forward-principal=false` | Fills the trusted `principal` wire field from `exchange.getPrincipal()`. With Spring Security WebFlux, that is the `ReactiveSecurityContextHolder` authentication, with its authorities; anonymous tokens are skipped. |
| `VesperaReactiveProxyHandler` | (`controller-enabled=true`) | The `WebHandler` that dispatches to Rust. |
| `VesperaStreamingExecutor` | (`controller-enabled=true`) `vespera.bridge.reactive-streaming.*` | Dedicated, bounded pool the streamed responses run on (see **Streaming**). Closed with the context. |
| `VesperaReactiveHandlerMapping` | order `LOWEST_PRECEDENCE - 10` | Maps `include-patterns` / `exclude-patterns`. `@Controller`s and `RouterFunction`s win; static resources come after. An `AbstractHandlerMapping`: with `cors=spring` it applies the global CORS mappings of the `WebFluxConfigurer` beans (`addCorsMappings`) to proxied paths. |
| `VesperaReactivePreflightFilter` | (`cors=rust`) | WebFlux answers CORS preflights inside `DispatcherHandler` without invoking a handler, so this `WebFilter` routes owned-path preflights to Rust. |

**Dispatch.** Buffered requests go through `VesperaBridge.dispatchAsync`, so a Netty event loop never blocks (streamed ones: see **Streaming** below; without the two thread changes: see **Ready handlers on the event loop**):

- The request body is aggregated, capped by `max-buffered-request-bytes`. A declared or actual excess answers `413`.
- The response is built and written on the event loop of its connection, whichever thread completed the call (a Tokio worker, a streaming thread, the thread a principal arrived on); on a server other than reactor-netty, on `Schedulers.parallel()`. Never on the Tokio worker. A `DispatchObserver` runs there too, so it must not block. Spring Boot 3 ships reactor-netty 1.2, which can stop reading a kept-alive connection for good when a response is completed on another thread.
- The response is written as one zero-copy buffer, capped by `max-buffered-response-bytes` (`500`). The Rust handler already ran for a response dropped by that cap, so for an unsafe method the WARN line says `handler already ran (response lost; do not retry blindly)`, as it does on the servlet proxy.
- A `java.lang.Error` (Netty's `OutOfDirectMemoryError` from a body write, ...) ends the exchange like any other failure — the proxy `500` while nothing was committed, an aborted connection afterwards — and the observers run; one inside a streamed response is then rethrown on the streaming thread.
- **Cancel-on-disconnect.** When the client goes away, the `Mono` is cancelled, which cancels the `CompletableFuture`, and the native task is dropped at its next poll. This is the same `cancel0` path as the servlet `ASYNC` mode. Observers see such a request with status `499`, one that leaves during its upload too, which never reaches Rust.
- **Bodies the server refuses.** Rust only ever sees a whole body. reactor-netty answers a malformed chunk with `400` itself (observers see `400`), and a client that takes longer than an `HttpServer` with `readTimeout` or `requestTimeout` waits is answered `408`.

**Shared behaviour.** The following work exactly as on the servlet side:

- `HeaderPolicy` (hop-by-hop and `Connection`-nominated headers). Every name a `Connection` header nominates is treated as hop-by-hop, in both directions and however many there are (RFC 9110 section 7.6.1); the header value size is the only bound, so a long list is never cut short and its named headers forwarded.
- the request id (`vespera.bridge.request-id.*`, put in the MDC around the dispatch call)
- `remote_addr` and `scheme`
- CORS ownership (`cors=spring|rust`)
- `DispatchObserver` beans, `MicrometerDispatchObserver` and the health indicator
- WebSockets (see [WebSockets](#websockets))
- `vespera.bridge.native.*`, `library-name` and `shutdown-on-close`
- the `VesperaClient` bean

**Streaming.** A request whose `Accept` header asks for `text/event-stream`, `application/x-ndjson` or `application/stream+json` (the same media types as `SmartDispatchModeResolver`) is dispatched through the native header-first streaming symbol (`dispatchStreamingWithHeader`) on a dedicated, bounded `VesperaStreamingExecutor` — never on Reactor's shared `Schedulers.boundedElastic()`, so SSE clients cannot starve the rest of the application's blocking work. The body is backpressured: each Rust write becomes one buffer of at most 64 KiB (larger writes are split), written with `writeAndFlushWith`, so every chunk Rust emits is flushed to the client. The status and headers are sent as soon as the Rust body waits, even for its first chunk, so an `EventSource` opens before the first event exists. A client that stops reading holds at most about 2 MiB per stream in the writer (reactor-netty prefetches 32 buffers) before the Rust write blocks. A disconnect ends the blocking writer, and the native side stops on the failed write.

A bodyless `GET` whose `Accept` could still match a stream — none, `*/*`, `text/*` or `application/*` (what `fetch()`, `curl` and most HTTP clients send) — takes the same header-first path, because an SSE / NDJSON endpoint it did not explicitly ask for would otherwise never be sent on the buffered path (held until the buffered-response cap answered `500`). Its body is held in Java and written once with its `Content-Length` when the Rust body completes without waiting (every in-memory response), and streamed as soon as it turns out to be a stream: a Rust body that waits for its next frame, or more than `min(max-buffered-response-bytes, 1 MiB)` bytes (1 MiB when the cap is `0` / unlimited; servlet `DIRECT` parity). An event-stream / NDJSON `Content-Type` is never given a `Content-Length` and is held like an explicit stream (below). When the streaming executor is saturated, such a request falls back to the buffered path instead of `503`. Like every streamed response (and the servlet `SYNC` / `DIRECT` modes), it is not cancelled while the Rust handler is still producing the header; a disconnect stops it at its next write. Send a concrete non-streaming `Accept` (`application/json`) to keep a slow / long-polling `GET` on the cancellable buffered path. All other requests (`HEAD`, request bodies, non-streaming `Accept`) take the buffered path. A stream that fails after the Rust header (a panic or a body error, `VesperaStreamAbortedException`) is answered like the servlet proxy does: an explicit stream (and an implicit one whose Rust `Content-Type` is an event-stream / NDJSON stream) holds its first body bytes until the Rust body would wait (or more than 64 KiB, or the end of the body), so while nothing was committed the Rust status and headers (`Set-Cookie`, `Cache-Control`, ...) are discarded and the proxy writes its own `500` (`panic in Rust engine` / `response body stream error`, `DispatchEvent.panicked` set for a panic); once bytes reached the client, the connection is aborted so the response never looks complete.

Each streamed response holds one streaming thread for its lifetime. The pool is capped twice:

```yaml
vespera.bridge.reactive-streaming:
  max-threads: 0     # concurrent streams; default 0 = 10 x available processors
  max-queued: 100    # streams waiting (FIFO) for a free thread; default 100
```

Once `max-threads` streams run and `max-queued` more wait, a further explicitly streaming request is answered `503` with the body `vespera streaming capacity exhausted` before anything is dispatched or committed (observers see `503`, mode `STREAMING`). A client that disconnects while its stream is still queued frees its slot at once and is never dispatched to Rust. Buffered requests never use this pool; an implicitly streamed `GET` that finds it full is served buffered instead. Idle streaming threads time out after 60 s; closing the context stops admitting streams and lets running ones finish. Replace the bean (`@ConditionalOnMissingBean`) to share one executor between several handlers, or pass one to the public `VesperaReactiveProxyHandler` constructor.

**Ready handlers on the event loop (opt-in).** A buffered request changes threads twice: the event loop hands it to a Tokio worker, and the worker hands the answer back. With

```yaml
vespera.bridge:
  reactive-poll-first: true   # default false
```

the event loop runs the Rust handler itself up to its first wait. One that never waits (validation, a lookup in memory, a health check) is answered without a change of thread; one that waits goes on from there on a Tokio worker. On four CPUs under full load that made 14 to 23 % more requests per second of a small `GET` or a 1 KiB JSON `POST`, with 12 to 19 % less CPU time for each and about half the 99th percentile of the latency. At a fixed rate on two CPUs (4,000 to 28,000 small `GET`s per second) the median latency falls by 41 to 56 % and the 99th percentile by 48 to 68 %, to what a WebFlux handler written in Java takes there. Cancel-on-disconnect, the deadline, the limits, shutdown, panics and observers work as without it.

Leave it off when

- a handler **computes for long or blocks before its first `.await` that waits** (`std::thread::sleep`, a synchronous database driver, `block_in_place`, a contended lock): every connection of that event loop stands still meanwhile, exactly as such a handler holds up a Tokio worker of a plain axum server. Once the handlers a loop ran took 1 ms together, it sends further requests to the workers until it has taken up an answer again, but it cannot interrupt a handler.
- the event loops are fewer than the CPUs the handlers need (`reactor.netty.ioWorkerCount`): the work of the handlers moves from the Tokio workers to the loops, which then limit the throughput.
- Rust calls Java code that blocks on Reactor (`Mono.block()`): an event loop refuses that with an `IllegalStateException`.
- a handler needs a Tokio task around it from its first line (`tokio::task::id()` panics without one): the first poll runs in the runtime (`tokio::spawn`, timers and sockets work) but outside any task, as on virtual threads.

It applies to buffered requests of up to 128 KiB (wire header and body) on reactor-netty. Everything else takes the path it takes without the option: larger requests, streams, a `GET` whose `Accept` may match a stream (`*/*`, see **Streaming**), and a request that another thread completed (a filter that changed schedulers, a principal looked up elsewhere).

**Form bodies read by a `WebFilter`.** `exchange.getFormData()` consumes an `application/x-www-form-urlencoded` body (Spring Security's `CsrfWebFilter` calls it for every unsafe form request), and reactor-netty cannot replay it. When the body comes back empty or short, the proxy rebuilds it from the cached form data (re-encoded in the `Content-Type` charset, else UTF-8) and forwards the matching `Content-Length`. Values are grouped per name (`a=1&b=2&a=3` arrives as `a=1&a=3&b=2`).

**Properties that do not apply to WebFlux:** `dispatch-mode` (there is no `DispatchModeResolver`: the proxy always uses async dispatch, or streaming per `Accept`), `direct-retry-on-overflow`, `async-pool-size` and `clear-threadlocals-after-request`.

**Limitations:**

- Request bodies are always aggregated; there is no streamed upload equivalent of `BIDIRECTIONAL_STREAMING`.
- Each streamed response holds one streaming thread for its lifetime, so size `vespera.bridge.reactive-streaming.max-threads` for many concurrent SSE clients. An idle stream notices a disconnect only at its next write.
- `HEAD` is never streamed.
- A form body that a filter already consumed through `exchange.getFormData()` is rebuilt from the cached form (see **Form bodies read by a `WebFilter`** above), so interleaved repeated names arrive grouped per name.
- A path that a user `@Controller` owns for another HTTP method answers `405` from Spring rather than falling through to Rust.
- The springdoc document integration (`/v3/api-docs` documents, `group` / `merge` modes) is servlet-only; the Swagger UI path excludes also apply on WebFlux (see *springdoc-openapi (Swagger UI)* below).
- `VesperaClient.send()` blocks. From reactive code, use `sendAsync()` (`Mono.fromFuture(...)`).

## WebSockets

Both proxies serve the [WebSocket routes](https://github.com/dev-five-git/vespera#websockets) of the Rust app. Build the library with the `ws` feature; there is nothing to write in Java:

```toml
vespera = { version = "0.10", features = ["jni", "ws"] }
```

The app answers the handshake like any other request, after Spring Security and your filters. After a `101` the server takes the connection over: it speaks the protocol with the client, and the messages go to the app and back. An open WebSocket holds no thread. `DispatchObserver`s hear of the handshake (status `101`), not of the messages.

The server needs WebSocket support. The Tomcat, Jetty and Undertow starters of Spring Boot have it, and so has reactor-netty. On a server without it the app refuses the handshake (`426`), and the proxy logs the reason once.

**Origins.** A browser lets any page open a WebSocket to any server, sends the cookies along and does not apply CORS. So only the pages of the server itself (the host and port of the request) may open one, and others are answered `403`. Name those that may:

```yaml
vespera:
  bridge:
    websocket:
      allowed-origins:       # default: none; "*" = all
        - https://app.example.com
      enabled: true          # default; false = every handshake is an ordinary request
```

Behind a reverse proxy that changes `Host`, name the origin of your own pages too, or set `server.forward-headers-strategy`. A client that is not a browser sends no `Origin` and is let in.

**What else to know:**

- **A slow client** makes the app's `send` wait.
- **A slow app** makes Tomcat and WebFlux stop reading from the client. Jetty and Undertow have no way to do that on the servlet stack: what the app has not read is kept, up to `max-buffered-request-bytes`, and beyond that the WebSocket is closed with `1013`.
- **The longest message** is up to the app on the servlet stack (`WebSocketUpgrade::max_message_size`, 64 MiB). WebFlux puts a message together before it hands it on, so there it is also limited: by `max-buffered-request-bytes` on reactor-netty, by the server's own limit on another server (Tomcat 8 KiB, Jetty 64 KiB). A longer one closes the WebSocket with `1009`.
- **Pings** of the client are answered by the server; the app does not see them. Pings that the app sends, and the pongs to them, pass through.
- **There is no compression** (`permessage-deflate`), as on the app's own server. Only WebFlux on Tomcat or Jetty has it: there the server agrees on it with the client itself.
- **The end.** A close code of the app reaches the client and the other way round. An app that ends without one, by a panic or because the Rust runtime was shut down, closes the WebSocket with `1011`.
- **Named apps:** a browser cannot set the `X-Vespera-App` header of a WebSocket, so its handshakes go to the default app unless your `AppNameResolver` / `ReactiveAppNameResolver` goes by the path, for example.
- WebSockets have not been tested in a GraalVM native image.

## Multi-app routing

Register multiple named apps on the Rust side with `vespera::jni_apps!`:

```rust
// src/lib.rs of your cdylib crate
pub fn create_app()  -> axum::Router { vespera!(title = "Default") }
pub fn admin_app()   -> axum::Router { vespera!(dir = "admin_routes",  title = "Admin")  }
pub fn public_app()  -> axum::Router { vespera!(dir = "public_routes", title = "Public") }

vespera::jni_apps! {
    "_default" => create_app,
    "admin"    => admin_app,
    "public"   => public_app,
}
```

From the Java side, the default `HeaderAppNameResolver` selects an app per request:

```bash
# Default app (no header)
curl http://localhost:8080/health

# Admin app
curl -H "X-Vespera-App: admin" http://localhost:8080/dashboard

# Public app
curl -H "X-Vespera-App: public" http://localhost:8080/info
```

Each app's URLs are independent — the same `/users` path can mean different things in `admin` vs `public` apps.  Unknown app names return `404`. Invalid app names (special characters, > 64 bytes) return `400` only when app selection is unrestricted; with `vespera.bridge.exposed-apps` set, any name outside the allowlist (invalid ones included) is answered `404` by the proxy before dispatch.

### Security: the app header is client-controlled

> **Set `vespera.bridge.exposed-apps`.** `X-Vespera-App` comes from the client.
> Without an allowlist **any client can route any URL into any registered app**:
> `GET /users` with `X-Vespera-App: admin` reaches the `admin` app's `/users`,
> sailing past a Spring Security rule that only protects `/admin/**` (path-based
> rules never see which app the request lands in).

```yaml
vespera:
  bridge:
    exposed-apps: [public]   # only these (+ the default app) are selectable
```

- With `exposed-apps` set, any other app name is answered with **`404` by the proxy itself — the request is never dispatched to Rust**. The default app (`_default`, or no header) is always selectable.
- An allowlist that names no app is **rejected at startup** with `IllegalArgumentException`: an empty value (`exposed-apps: []`, or an unset placeholder such as `${ADMIN_APP:}`) used to mean "unrestricted" and now fails context startup. Remove the property to allow any app; the same applies to the `HeaderAppNameResolver` / `ReactiveHeaderAppNameResolver` constructors (`null` is the only unrestricted value).
- An entry that Rust would never accept as an app name (anything outside ASCII letters, digits, `_` and `-`, or longer than 64 characters, after surrounding ASCII whitespace is trimmed) also **fails startup** with `IllegalArgumentException` naming the entry. Such a name could never match a registered app, and a request selecting it would reach Rust and answer `400` instead of the proxy `404`.
- Without it the old behaviour is kept, but the first request that selects a non-default app logs a one-time `WARN`.
- Apps that must not be reachable from the public internet should not be selectable at all: either leave them out of `exposed-apps` and reach them through a separate deployment, or let a **trusted gateway** set the header (and strip any client-supplied copy), or replace the resolver with one that derives the app from something the client cannot forge (path, host, authenticated principal) — a custom `AppNameResolver` bean may throw `UnknownAppException` to produce the same pre-dispatch `404`.
- The selection header is **not forwarded** to Rust (`AppNameResolver.selectionHeaderName()`), so handlers never see — or trust — it.

See [`examples/rust-jni-demo/`](../../examples/rust-jni-demo/) for a complete working example with two registered apps, including an admin dashboard route reachable only via the `admin` app.

## CORS

Spring MVC answers every CORS **preflight** (`OPTIONS` with `Origin` and `Access-Control-Request-Method`) itself, before any controller runs. Before 0.6 a preflight therefore never reached the Rust router: without a Spring CORS configuration Spring answered it with an empty `200` carrying no `Access-Control-Allow-Origin` (so the browser blocked the real request), and with one *and* a Rust `CorsLayer` the actual responses carried duplicate `Access-Control-Allow-Origin` headers (browsers reject those).

`vespera.bridge.cors` picks the owner:

| Value | Preflights | `Access-Control-*` on responses |
|---|---|---|
| `rust` (default) | Routed to the proxy by a highest-precedence handler mapping (`VesperaPreflightHandlerMapping`), so the Rust router answers them — configure a `tower_http::cors::CorsLayer` there. A preflight whose actual request a Java handler serves (see below) stays with Spring | A Rust header replaces one Spring or a filter already set |
| `spring` | Answered by Spring MVC (`WebMvcConfigurer#addCorsMappings`, `@CrossOrigin`) or Spring Security `http.cors()` — the pre-0.6 behaviour. On WebFlux: `WebFluxConfigurer#addCorsMappings` (applied by `VesperaReactiveHandlerMapping`; a disallowed origin gets `403`) or a `CorsWebFilter` | A Rust header is dropped when Spring already set it |

**Java endpoints keep their own CORS.** With `rust`, a preflight is routed to Rust only when Rust would also serve the actual request. The bridge asks the application's other handler mappings which handler `Access-Control-Request-Method` + the same path would reach. When that handler is a Java one (a `@RestController` with `@CrossOrigin` at `/java/x`, a router function, an actuator endpoint), or a Java mapping rejects the request (for example `405`), Spring answers the preflight with that handler's CORS configuration. Rust paths are unchanged. The same rule applies to the servlet `VesperaPreflightHandlerMapping` and the WebFlux `VesperaReactivePreflightFilter`. It holds only when they are context beans (the autoconfigured ones are). Built by hand outside a context, they route every owned preflight to Rust.

**Interceptors do not run on a Rust preflight.** A preflight routed to Rust is answered by the proxy handler alone, so `HandlerInterceptor`s registered through `WebMvcConfigurer#addInterceptors` run for the actual request but not for its preflight. Preflights carry no credentials, so keep authentication in the Spring Security filter chain (which does see `OPTIONS`) or in the Rust handler. A preflight that Spring answers keeps its interceptors.

With `rust`, do not also configure Spring CORS for proxied paths, and do not enable Spring Security's `http.cors()` (its `CorsFilter` answers preflights before they reach Spring MVC). Without a CORS layer in Rust, a preflight gets whatever the router answers for `OPTIONS` (axum: `405` for a route without an `OPTIONS` handler).

**Preflights of named apps reach the default app.** A browser preflight never carries the value of the app-selection header (`X-Vespera-App`): `Access-Control-Request-Headers` lists only its name. The default `AppNameResolver` / `ReactiveAppNameResolver` therefore send every preflight to `_default`, and a named app's own `CorsLayer` never answers it. With multi-app routing and `cors=rust`, put a `CorsLayer` that covers the named apps' origins on the default app's router, select the app by path in a custom resolver, or use `cors=spring`.

## Spring Security

The proxy is an ordinary Spring MVC controller, so Spring Security's filter chain runs in front of it:

- **CSRF blocks proxied writes by default.** With Spring Security on the classpath, `CsrfFilter` rejects every `POST` / `PUT` / `PATCH` / `DELETE` without a CSRF token with `403` before the proxy runs. For a token-authenticated JSON API, disable CSRF for the proxied paths (`http.csrf(csrf -> csrf.ignoringRequestMatchers("/api/**"))`) or implement the token exchange; keep it for cookie-session browser forms.
- **`Json<T>` is no CSRF defence here.** Rust gives a request body without `Content-Type` the header `content-type: application/json` (bidirectional streaming: unless the request declares `Content-Length: 0`), so axum's `Json<T>` accepts it. A browser can send such a body cross-site as a CORS "simple" request — `fetch(url, {method: "POST", credentials: "include", body: new Blob(['{...}'])})` sends no `Content-Type` and no preflight — with the victim's session cookie, and the proxy forwards the cookie-derived principal. If you disable CSRF for cookie-authenticated proxied paths, use `SameSite=Lax`/`Strict` session cookies or check `Origin` / `Sec-Fetch-Site` (or require a custom request header, which forces a preflight) in Spring or in the Rust handler. Checking `Content-Type` in the handler does not help: the handler sees the defaulted value. **Recommended for browser-facing apps: turn the default off** with `vespera.bridge.native.default-json-content-type=false` (or `VesperaBridge.configureDefaultJsonContentType(false)` before the first dispatch, `-Dvespera.request.defaultJsonContentType=false`, `VESPERA_DEFAULT_JSON_CONTENT_TYPE=false`): an untyped body then reaches Rust without `Content-Type` and `Json<T>` answers `415`. The default stays `true` for compatibility with clients that omit the header.
- **Match on the path Rust sees.** Authorization rules match the servlet path. The proxy forwards the path *within the application* (context path and a prefix servlet mapping stripped, `;` path parameters dropped — see [Operability](#client-address-scheme-and-servlet-path)), so write rules against that path, not the raw request URI, and keep Spring's default `StrictHttpFirewall` (it rejects encoded `/`, `;`, `..` that could make a path look different to Spring and to Rust).
- **App selection bypasses path rules.** `X-Vespera-App` picks a whole router; restrict it with `vespera.bridge.exposed-apps` (see [Multi-app routing → Security](#security-the-app-header-is-client-controlled)) or with a custom `AppNameResolver` that checks the authenticated principal.
- **The authenticated principal is forwarded for you — don't use headers for it.** The proxy puts the authenticated user into the trusted `principal` wire field (see [Forwarded principal](#forwarded-principal)), which a client cannot set; Rust handlers take `vespera::inprocess::Principal`. Do not identify the user from a forwarded `X-User`-style header: request headers are client-controlled unless every copy is stripped.
- **Preflights.** With `vespera.bridge.cors=rust`, permit unauthenticated `OPTIONS` preflights (`.requestMatchers(HttpMethod.OPTIONS, "/**").permitAll()`), or browsers cannot reach the Rust CORS layer.
- **Multipart + CSRF.** When `CsrfFilter` looks for the token in a request *parameter* (no `X-CSRF-TOKEN` header), the container parses a multipart body to find it, and the proxy can no longer forward that body (`500`, see [Multipart uploads](#multipart-uploads)). Send the token as a header or exclude the proxied upload paths from CSRF.

### Forwarded principal

The proxy asks the `PrincipalResolver` bean for the request's authenticated principal and sends it in the request wire header's `principal` field — a side channel only the bridge writes, never built from client headers. The default `ServletPrincipalResolver` forwards `HttpServletRequest.getUserPrincipal()` (set by the servlet container or by Spring Security's request wrapper) by name, plus — when Spring Security is on the classpath (the bridge does not depend on it) — the `Authentication`'s `getAuthorities()`. Anonymous requests forward nothing. Forwarding is on by default: the value comes from server-side authentication, so it is safe to pass, and Rust handlers that do not ask for it ignore it.

```rust
use vespera::inprocess::Principal;

#[vespera::route(get)]
pub async fn me(principal: Principal) -> String {          // 401 when anonymous
    format!("{} admin={}", principal.name, principal.has_authority("ROLE_ADMIN"))
}
// Option<Principal> never rejects; Extension<Principal> also works (500 when absent).
```

- `vespera.bridge.forward-principal=false` forwards no principal.
- A custom resolver replaces the default, e.g. to add token claims as attributes:

  ```java
  @Bean
  PrincipalResolver principalResolver() {
      ServletPrincipalResolver servlet = new ServletPrincipalResolver();
      return request -> {
          VesperaPrincipal p = servlet.resolvePrincipal(request);
          return p == null ? null
                  : new VesperaPrincipal(p.name(), p.authorities(), Map.of("tenant", tenantOf(request)));
      };
  }
  ```

  Build it only from authentication state the server established, never from raw request headers.
- A hand-written `VesperaBridge.HeaderSource` forwards one by overriding `principal()`.

## springdoc-openapi (Swagger UI)

An application that uses [springdoc-openapi](https://springdoc.org/) for its Java controllers gets the Rust routes into the same Swagger UI. The integration (`VesperaSpringdocAutoConfiguration`) activates by itself when springdoc is on the classpath — springdoc stays **your** dependency (`org.springdoc:springdoc-openapi-starter-webmvc-ui`, 3.x for Boot 4, 2.8+ for Boot 3.5); the bridge only compiles against it. Both swagger-core lines work: 2.2.x on Jackson 2 (springdoc 2.x and up to 3.2.0) and 3.x on Jackson 3 (springdoc 3.2.1+). The bridge links against no Jackson version (tested with springdoc 2.10.2, 3.2.0 and 3.3.0).

**Swagger UI paths are never proxied.** The proxy's catch-all would otherwise win over springdoc-ui's resource handler, sending `/swagger-ui/index.html` and its assets to Rust (`404`). So when springdoc's UI is configured (the servlet `org.springdoc.webmvc.ui.SwaggerConfig` or WebFlux `org.springdoc.webflux.ui.SwaggerConfig` is a bean and `springdoc.swagger-ui.enabled` is not `false`), its paths are added to the proxy's excludes automatically:
- `springdoc.swagger-ui.path` (default `/swagger-ui.html`);
- `<its parent>/swagger-ui/**` (`/swagger-ui/**` by default; `/docs/swagger-ui/**` for `path: /docs/ui.html`);
- on WebFlux also `<springdoc.webjars.prefix>/swagger-ui/**` (`/webjars/swagger-ui/**`).

They are added to your `vespera.bridge.exclude-patterns` and apply to the proxy mapping, the CORS preflight routing and the WebFlux handler mapping. The API documents (`/v3/api-docs/**`) are Spring controllers and need no exclude.

**Requirement:** the Rust app serves its document — add `spec_url` to `vespera!`:

```rust
pub fn create_app() -> axum::Router {
    vespera!(spec_url = "/openapi.json", title = "My API", version = "1.0.0")
}
```

The bridge fetches it **in-process** (a native `GET /openapi.json` dispatch, no HTTP or socket), so it is always the document of the loaded cdylib, including any `merge = [...]`. A different route goes in `vespera.bridge.springdoc.spec-path` (per app: `spec-paths.<app>`; for an app name with `_`, such as `_default` or `my_app`, Spring Boot's bracketed map-key form `spec-paths.[my_app]` is recommended: the binder drops the `_` and lower-cases an unbracketed key, and the bridge then matches the app by that bound form, so `spec-paths.my_app` still works but collides with an app named `myapp` (both bind to `myapp`)); to read it from somewhere else (e.g. the `openapi.json` written by `vespera!(openapi = ...)`, bundled as a resource), register your own `VesperaOpenApiSource` bean.

Two modes (`vespera.bridge.springdoc.mode`):

| Mode | Result |
|---|---|
| `group` (default) | Every documented app becomes its own entry of the Swagger UI definition dropdown (`vespera`, `vespera (admin)`, …), served **verbatim** at `/v3/api-docs/vespera/<app>` (below a context path or `spring.mvc.servlet.path`, a document without `servers` gets that path as its server, so "Try it out" stays in the application). springdoc's own document stays as it is and is listed as `application` (selected first) unless you configured `springdoc.swagger-ui.urls` or springdoc groups — those are kept. |
| `merge` | The Rust paths, components and tags are merged into springdoc's default `/v3/api-docs` (an `OpenApiCustomizer`): paths outside `include-patterns` / inside `exclude-patterns` are dropped; a path springdoc already documents keeps the Java definition (logged); a different component under a clashing name is renamed `vespera_<Name>` (`<app>_<Name>` for a named app) with every `$ref` rewritten (for a security scheme also the keys of the Rust security requirements, operation-level and copied top-level, e.g. `[{"bearer": []}]` → `[{"vespera_bearer": []}]`), an identical one is shared; an `operationId` already in use is renamed the same way (`list` → `vespera_list`), and the Rust document's links with it; a named app's operations get a required `X-Vespera-App` (`app-header`) parameter so "Try it out" reaches it; the Rust top-level `security` is copied onto its operations; the Rust webhooks are merged by name like paths (not filtered by the proxy patterns, a name springdoc already documents keeps its definition, logged). springdoc caches the document, so initialise the native library before the first `/v3/api-docs` request. An app whose document cannot be merged (unavailable, malformed, or any failure including a `LinkageError`) is skipped with one WARN; springdoc's own document is still served. A Rust document nested deeper than 128 JSON levels is not merged either (same WARN): the bound keeps the merge's recursive passes, and swagger-core's own mapper, within a small thread stack. With `springdoc.api-docs.version=openapi_3_0` the Rust schemas are rewritten in the words of OpenAPI 3.0 (`"type": ["string", "null"]` → `nullable: true`, numeric `exclusiveMinimum` → boolean, …); a tuple (`prefixItems`) becomes an array of any of its element types. |

```yaml
vespera:
  bridge:
    springdoc:
      enabled: true                # false: no integration (the proxy stays hidden from springdoc)
      mode: group                  # group | merge
      spec-path: /openapi.json     # the Rust spec_url, dispatched in-process
      spec-paths:
        admin: /admin/openapi.json # per-app override
        "[my_app]": /my/openapi.json # recommended for a name with `_` (unbracketed it binds as "myapp")
        "[_default]": /root.json     # the default app: bracket it too (unbracketed it binds as "default")
      apps: [_default, admin]      # default: _default + vespera.bridge.exposed-apps
      docs-path: /v3/api-docs/vespera # group mode: documents served at <docs-path>/<app> (trailing / ignored; "/" or a pattern fails the startup)
      display-name: vespera        # group mode: Swagger UI label (named apps: "vespera (admin)")
```

- **Multi-app (`jni_apps!`):** every documented app gets its own definition (`group`) or is merged with the app header parameter (`merge`). Only `_default` and `vespera.bridge.exposed-apps` are documented by default; `<docs-path>/<app>` answers `404` for any other app, `503` while the native library is not loaded and `502` when the Rust route fails (e.g. no `spec_url` — the reason is logged).
- **Spec-path keys.** Spring Boot binds an unbracketed map key with `_` removed and upper-case letters lower-cased (`_default` becomes `default`, `my_app` becomes `myapp`), so `spec-paths._default` would also serve an app named `default`. Write every key that is not plain lower-case letters, digits and `-` in brackets (`"[_default]"`, `"[my_app]"`). A key that is still in bound form and shares its bound name with another documented app is reported by a startup WARN.
- In `group` mode "Try it out" on a named app's definition does not send `X-Vespera-App` (the Rust document does not know about it); use `merge` mode, or a gateway that selects the app.
- The documents live under springdoc's `/v3/api-docs/**`, so an existing Spring Security rule for the API docs covers them.
- The proxy's catch-all `/**` mapping is hidden from springdoc's document whenever springdoc is present.
- springdoc's `springdoc.api-docs.enabled=false` disables the integration too.

## Binary wire format

Both request and response use the same length-prefixed layout:

```
bytes 0..4    : u32 BE = header_json byte length N
bytes 4..4+N  : UTF-8 JSON
                  (request)  { "v":1, "method", "path",
                               "query"?, "headers"?, "app"?,
                               "remote_addr"?, "scheme"?,
                               "principal"? }
                  (response) { "v":1, "status", "headers",
                               "metadata", "validation_errors"? }
bytes 4+N..   : raw body bytes (UTF-8 text or binary —
                no encoding applied)
```

- `"v":1` is the protocol version. Mismatched versions return a `400` wire response with an explanatory plain-text body.
- `"principal"` is `null` or `{"name": string, "authorities"?: [string], "attributes"?: {string: string}}` (at most 1024 authorities and 1024 attributes; otherwise `400`). The bridge encoder forwards only the first `VesperaPrincipal.MAX_ENTRIES` (1024) of each and logs a one-time warning when it drops the rest. The bridge sets it from the `PrincipalResolver` only — see [Forwarded principal](#forwarded-principal).
- Multi-valued response headers (e.g. `set-cookie`) render as JSON arrays so semantics are preserved — they're never comma-joined.
- All failure paths (malformed wire, Rust panic, no app registered) return a valid length-prefixed response with status `4xx` / `5xx`, so the decoder never has to special-case errors.
- **Header values use a Latin-1 mapping.** Servlet containers expose header bytes as ISO-8859-1 strings and write response header chars back the same way, so each byte travels as the JSON char `U+0000–U+00FF`. Rust maps a request value whose chars are all `≤ U+00FF` back to those bytes (a value with a wider char keeps its UTF-8 encoding), and renders every response value byte as one char — so a UTF-8 `Content-Disposition: attachment; filename="résumé.pdf"` reaches the client byte-for-byte (previously the whole value was dropped). ASCII values are unchanged.

## Dispatch modes

`VesperaBridge` exposes six `byte[]`-based native methods plus a
direct-buffer path — all sharing the same wire format, same registered
router, and same panic-safe `catch_unwind` discipline:

| Method | Mode | Java side return | Memory footprint |
|---|---|---|---|
| `dispatchBytes(byte[])` | sync | `byte[]` (header + body) | full body in memory |
| `dispatchAsync(CompletableFuture<byte[]>, byte[])` | async (`CompletableFuture`) | `void` (future completes) | full body in memory |
| `dispatchStreaming(byte[], OutputStream)` | sync, response-streaming | `byte[]` (header only) | chunk-bounded response |
| `dispatchFullStreaming(byte[], InputStream, OutputStream)` | sync, **bidirectional streaming** | `byte[]` (header only) | chunk-bounded both ways |
| `dispatchStreamingWithHeader(byte[], Consumer<byte[]>, OutputStream)` | sync, response-streaming | `void` (header via callback, fires before first body byte) | chunk-bounded response |
| `dispatchFullStreamingWithHeader(byte[], Consumer<byte[]>, InputStream, OutputStream)` | sync, bidirectional streaming | `void` (header via callback) | chunk-bounded both ways |
| `dispatchDirect(ByteBuffer, int, ByteBuffer)` | sync, **direct buffers** | `int` (response length / overflow code) | full body, but no Java heap arrays |

Pick the mode that matches your workload:
- Small JSON RPC, single request/response → `dispatchBytes`
- Hot small/bounded payloads where JNI copy overhead matters → `dispatchDirect` / `dispatchDirectPooled`
- Async I/O coordination (parallel Java requests, non-blocking) → `dispatchAsync` + `CompletableFuture`
- Large download / streaming response (video, PDF, server-sent events) → `dispatchStreaming` + `OutputStream`
- **Large upload + large download** (file transfer proxy, video transcoding, 1 GB ↔ 1 GB) → `dispatchFullStreaming` + `InputStream` + `OutputStream`
- The `*WithHeader` variants let Spring-style controllers commit status/headers from the callback **before** the first body byte is written

## Direct buffer dispatch (no JNI region copies)

`dispatchDirect(ByteBuffer in, int inLen, ByteBuffer out)` reads the
wire request from a **direct** `ByteBuffer` and writes the wire
response into another, eliminating the two JNI
`GetByteArrayRegion`/`SetByteArrayRegion` copies and the per-call Java
heap array allocations that `dispatchBytes` pays.  On the success path
the response is **streamed straight into the out buffer** (wire header
first, then each body frame at its final offset) — no intermediate
response `Vec`.  To be precise about what remains: one plain native
memcpy on the request side (axum requires owned request bytes) plus
the per-frame body copies; `422` responses are materialised internally
to keep `validation_errors` hoisted in the wire header.  Measured on the
tiny `/health` round-trip: `direct_pooled` 2,349 ns/op versus
`sync_dispatch_bytes` 2,930 ns/op (~1.25×) in
[`docs/jni-before-after-2026-06-11.md`](docs/jni-before-after-2026-06-11.md),
and ~2,200 versus ~3,200 ns (~1.45×) in the dispatch-mode table above.
The repository has no larger-payload measurement of this path.

Contract:
- Both buffers MUST be direct (`ByteBuffer.allocateDirect`); heap
  buffers are rejected with `IllegalArgumentException` before crossing
  JNI. `out` MUST also be writable (the native side writes the response
  into it); a read-only `in` is accepted, because the request is only read.
- The request is read from absolute offsets `in[0..inLen]` — the
  buffer's position/limit are **ignored**; `inLen` is authoritative.
- Return `>= 0`: a complete wire response occupies `out[0..n]`.
- Return `< 0`: `-(requiredSize)` — the response did not fit; buffer
  contents are undefined (a prefix may have been written).
  `requiredSize` is exact, but **retrying the raw `dispatchDirect`
  re-runs the Rust handler**, so only retry safe requests.  (The pooled
  API below does not re-run: it fetches the stashed response.)
- An `out` smaller than `VesperaBridge.MIN_DIRECT_OUT_BYTES` (1 KiB)
  returns `-(1024)` **without running the handler** (such a buffer could
  not hold a synthesized panic / timeout response, so a retry would re-run
  a failing handler); retrying with at least 1 KiB dispatches normally.
- `Integer.MIN_VALUE`: response exceeds 2 GiB (unrepresentable).

`dispatchDirectPooled(byte[] wireRequest, boolean retryOnOverflow)`
wraps the raw call with per-thread reusable direct buffers (16 KiB
response / 8 KiB request initial, doubling up to the `vespera.direct.maxBufferBytes` system
property, default 4 MiB) and returns a read-only view of the response
valid until the next dispatch on the same thread.  On response
overflow the finished response stays in a native stash and is copied into
a grown pooled buffer — **the handler is not re-run**, whatever
`retryOnOverflow` says.  The stash holds at most 4096 entries and 4 x the
native buffered-response cap (1 GiB with the 256 MiB native default, 256 MiB
under Spring's 64 MiB default; 1 GiB when that cap is unlimited); an entry
lives 30 s unless it is redeemed, and a live entry is never evicted early (a
sweeper task on the shared runtime releases expired entries without waiting
for the next overflow).  The ceilings are configurable (see the table
below: `vespera.direct.stash.*`).  A fresh overflow past a ceiling is
answered with a complete `500` wire whose metadata carries
`"handler_ran":"true"` (`VesperaResponse.handlerRan()`): the handler already
ran, so the request must **not** be retried blindly.  The Spring proxy logs
one WARN for it (worded "handler already ran (response lost; do not retry
blindly)" for unsafe methods).  A response beyond the pool cap or a
`text/event-stream` response is kept in the stash: the Spring proxy path
(`keepStash`) throws `StashedOverflowException` (a `BufferTooSmallException`
subclass, carrying `requiredSize`) and streams it from the stash.  Only the
non-keeping variant releases the stash entry and throws a plain
`BufferTooSmallException(requiredSize)`.

A request larger than `vespera.direct.maxBufferBytes`, and any pooled
dispatch on a virtual thread, goes through the heap path instead. Start the
JVM with `-Dvespera.direct.oversize-policy=throw` (default `heap-fallback`)
to have such a call rejected with a `BufferTooSmallException` whose
`dispatched()` is `false`, before anything ran; the Spring proxy streams that
request.

The fastest variant skips the intermediate wire `byte[]` entirely —
`dispatchDirectPooled(appName, method, path, query, headers, body,
retryOnOverflow)` encodes straight into the pooled direct buffer via
`encodeRequestInto(...)`, so the body is copied heap→direct exactly
once.  `encodeRequestInto(..., ByteBuffer target)` is also public for
callers managing their own buffers; it returns the bytes written or
`-(required)` without touching the buffer when `target` is too small
(an encoding-side signal — no dispatch has run, growing and retrying
is always safe, unlike the response-overflow retry).

For the Spring proxy, `SmartDispatchModeResolver` is the
**autoconfigured default since 0.2.0** — `DispatchMode.DIRECT` /
`SYNC` activate automatically on small bounded requests, no property
required.  Restore the pre-0.2.0 default (every request that may carry
a body streams both ways) with:

```yaml
vespera:
  bridge:
    dispatch-mode: bidirectional-streaming   # default since 0.2.0: smart
```

`smart` picks the cheapest safe path per request (measured on a small
`GET /health` round-trip through the real JNI boundary):

| Request shape | Mode | ns/round-trip |
|---|---|---|
| `Accept: text/event-stream` / `application/x-ndjson` / `application/stream+json` | `STREAMING` (body ≤ 256 KiB) | — |
| Small/bodyless + safe (GET/HEAD/OPTIONS) | `DIRECT` | ~2,200 |
| Small/bodyless + safe, on a **virtual thread** | `STREAMING` | ~7,700 |
| Small (≤ 256 KiB Content-Length, or provably bodyless) + unsafe (POST/PUT/PATCH/DELETE) | `DIRECT` since 0.10.0 (`SYNC` on a virtual thread) | ~2,200 (`SYNC` ~3,200) |
| Large or unknown-length body | `BIDIRECTIONAL_STREAMING` | ~24,100 |

A response that overflows the pooled buffer is fetched from the native
overflow stash (or streamed from it beyond the 4 MiB cap / for event
streams), so DIRECT no longer re-runs the handler; the safe-method gate
is kept for the rare re-dispatch fallback.  SYNC never re-runs the handler (safe for POST), but
buffers the full response on the JVM heap, which the request-size gate
keeps reasonable for JSON-RPC-shaped traffic.

**Safe requests on virtual threads stream their response.** The pooled
DIRECT buffers bind to the virtual thread, so on a virtual thread DIRECT
falls back to the buffered heap path, which has no overflow stash: a
large download would be answered `500` at
`vespera.bridge.max-buffered-response-bytes`, and an event stream requested
without `Accept: text/event-stream` would never flush. `smart` therefore
routes safe requests within the DIRECT gate to response-only `STREAMING`
on a virtual thread — the same result a platform thread gets from DIRECT.
The cost: a streaming call pins the carrier while the handler runs (see
**Carrier pinning** below) and a tiny `GET` takes ~7.7 µs instead of
~3.2 µs. To keep the parking `SYNC` route for small safe requests (never
pins across a wait, but the whole response is buffered, so the two limits
above apply), register the resolver yourself:

```java
@Bean
DispatchModeResolver dispatchModeResolver() {
    return new SmartDispatchModeResolver(
            SmartDispatchModeResolver.DEFAULT_MAX_DIRECT_BYTES,
            SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES,
            true); // parkSafeRequestsOnVirtualThreads
}
```

Custom policies can still register the bean directly (the property is
ignored when a user `DispatchModeResolver` bean exists):

```java
@Bean
public DispatchModeResolver dispatchModeResolver() {
    return new BidirectionalStreamingDispatchModeResolver();
}
```

### Virtual thread (Project Loom) limitation

The pooled direct-buffer methods (`dispatchDirectPooled`) keep their
reusable buffers in a `ThreadLocal`
(16 KiB response / 8 KiB request initial, growing to `vespera.direct.maxBufferBytes`, default
4 MiB).  In Java 21+, `ThreadLocal` binds to the **virtual thread**
(not the carrier thread) — so on a virtual thread each dispatch would
allocate a fresh direct buffer, lose all pooling benefit, and
accumulate off-heap memory until the virtual thread is
garbage-collected.

**Automatic mitigation (since 0.2.1; poll-first since 0.6):** `dispatchDirectPooled` detects
the calling thread via `Thread.isVirtual()` (resolved reflectively so
the library still targets Java 17) and, when it is a virtual thread,
**routes the request to the poll-first `ParkingDispatch.park` path
instead of the pooled direct buffer** (the virtual thread parks on a
future instead of pinning its carrier, see *Carrier pinning* below) —
no per-vthread off-heap accumulation, no configuration required.  The
DIRECT fast path keeps its pooling benefit on platform threads (Tomcat's
default request pool); virtual-thread deployments transparently fall
back to the heap path at a small per-call allocation cost.

**Carrier pinning:** a virtual thread blocked inside a native call is
pinned to its carrier.  On a virtual thread the proxy's `SYNC` path (the
heap fallback above, and `VesperaClient.send()`) therefore never blocks
natively across a wait.  Since 0.6 it is **poll-first**: the Rust dispatch
is polled once on the calling thread; a handler that completes without
waiting answers right there (pinned-call cost, ~1.3 µs p50), and one that
has to wait (I/O, timers) is handed to a Tokio worker while the virtual
thread parks on a `CompletableFuture` — the carrier is released for the
wait.  `-Dvespera.virtualThread.pollFirst=false` restores the pre-0.6
`dispatchAsync` + `join()` for every request (~15 µs p50 and ~1/5 the
throughput for a handler that never waits).  Both apply the
`vespera.async.maxInFlight` cap.  Measurements:
[`docs/virtual-thread-park.md`](docs/virtual-thread-park.md).  Platform
threads keep the direct call.  The streaming modes still pin (they write to
the servlet streams from the calling thread) — including the response-only
`STREAMING` that `SmartDispatchModeResolver` picks for safe requests on a
virtual thread (see the dispatch-mode table above); unsafe requests within
the SYNC gate take the parking `SYNC` route.

**Task context under poll-first:** the first poll runs on the calling
thread outside any Tokio task (inside the runtime context, so
`Handle::current()` / `tokio::spawn` work); only a pending remainder is
spawned.  A Rust handler therefore sees `tokio::task::try_id()` as `None`
(`tokio::task::id()` panics) until its first wait and the spawned task's id
afterwards, may resume on another OS thread (`thread_local!` state does not
carry over), and a `block_in_place` before the first wait blocks the
carrier.  `task_local!` values set with `LocalKey::scope` travel with the
future and are unaffected.  Handlers that need one stable task context set
`-Dvespera.virtualThread.pollFirst=false`.

You can still opt out of DIRECT entirely if you prefer streaming
end-to-end:
- Set `vespera.bridge.dispatch-mode=bidirectional-streaming` so DIRECT
  is never chosen by the autoconfigured resolver.
- Or use `dispatchBytes`, `dispatchStreaming`, or
  `dispatchFullStreaming` directly.
- Or lower `vespera.direct.maxBufferBytes` to reduce per-thread
  allocation size on platform threads.

`DispatchMode.BIDIRECTIONAL_STREAMING` works on virtual threads and
handles all payload sizes without pooling, but it pins the carrier thread
for the duration of the call (see above).

### Synchronous dispatch runtime semantics (background tasks)

Every dispatch mode runs on the **same shared multi-threaded Tokio
runtime**. `SYNC` and `DIRECT` `block_on` it from the calling Java thread,
so the request future runs on that thread while I/O, timers and any
`tokio::spawn`ed task use the shared drivers and workers. Connection pools
(sqlx / sea-orm, reqwest, hyper) created in one request keep working from
every other request and mode, and fire-and-forget `tokio::spawn` tasks make
progress on their own.

Worker count: `vespera.runtime.workerThreads` / `VESPERA_RUNTIME_WORKERS`;
blocking pool: `vespera.runtime.maxBlockingThreads` /
`VESPERA_RUNTIME_MAX_BLOCKING_THREADS` (default 512).

> Up to 0.5.x, `SYNC`/`DIRECT` used a per-Java-thread
> current-thread runtime; runtime-bound resources shared across requests
> could stall or fail with "runtime is shutting down".

### Operational sizing (threads & off-heap)

All dispatch modes share **one** process-wide multi-threaded Tokio runtime;
`SYNC`/`DIRECT` no longer create a runtime per Java request thread, so the
thread footprint no longer scales with the servlet pool size. On a large
servlet pool (e.g. 200 Tomcat threads) the steady-state cost is:

- **Off-heap**: the `DIRECT` fast path keeps two pooled direct
  `ByteBuffer`s per platform thread: a response buffer that starts at
  16 KiB and a request buffer that starts at 8 KiB (24 KiB per thread, about
  5 MiB for 200 threads). Each grows on demand, up to
  `vespera.direct.maxBufferBytes` (default 4 MiB) for one request. A grown
  buffer shrinks back only after a **quiet period**: every dispatch for at
  least 30 s — and at least 64 of them — used at most a quarter of it (it then
  shrinks to the smallest power of two holding twice the largest of those
  uses, never below its starting size); a buffer above
  `vespera.direct.maxRetainedBytes` (default 2 MiB) also shrinks, to at most
  that cap, after a quiet period spent under it. A shrink that turns out wrong
  (the buffer has to grow again) doubles the next quiet period, up to 8 min.
  The reason for the patience: the JVM frees a replaced direct buffer only
  when a GC runs, and the proxy allocates too little heap to trigger one, so
  a thread that serves one large response among many small ones must **keep**
  its grown buffer. (Up to 0.9.x it shrank after 8 small dispatches and
  regrew for the next large response; each cycle left a dead direct buffer
  behind until `-XX:MaxDirectMemorySize` forced a `System.gc()`, or — with
  `-XX:+DisableExplicitGC` — failed with `OutOfMemoryError: Cannot reserve
  ... direct buffer memory`.) The steady state of such a thread is therefore
  its largest recent response rounded up to a power of two, plus the 16 KiB
  starting buffer kept as a spare (a later shrink back to it allocates
  nothing): 152 KiB for a 100 KiB response, at most
  `maxRetainedBytes` + 24 KiB per buffer pair once things are quiet.
  That rule runs on the thread's own dispatches, so it never reaches a thread
  that **stopped** dispatching: after one burst of large responses, every
  worker of a fixed-size pool would keep its grown buffers for good (measured:
  16 idle threads that each served one 3 MiB response pin 64 MiB of direct
  memory; 200 threads, about 800 MiB). A low-priority daemon thread
  (`vespera-direct-sweep`, running only while some thread holds a grown
  buffer) therefore gives the starting buffers back to a thread whose pooled
  buffers went unused for `vespera.direct.idleReleaseMillis` (default 60 s;
  `0` turns it off; a thread that needs the buffer again within a few idle
  periods backs off, up to 16 min, so a large response every few minutes still
  keeps its buffer). The released buffers are unreachable from then on and
  their memory is returned by the next GC that processes them, like any direct
  buffer. A thread at the starting sizes is never touched and pays nothing for
  this; one holding a grown buffer pays one compare-and-set per dispatch.
  The sweeper thread ends by itself once nothing is left to watch; when the
  last Spring context that uses the bridge closes (or the runtime is shut
  down) the idle grown buffers are released at once and the thread ends with
  them, so a stopped web application does not keep it for an idle period.
  A response larger than the response buffer costs one native stash fetch,
  not a second handler run; if the grown buffer cannot be allocated (direct
  memory exhausted) the response is streamed from the stash instead of lost.
  The heap scratches (512 B header parse, 256 B header encode) follow the
  same rule; the body-copy scratch is a fixed 16 KiB (only used when the
  container stream takes no `ByteBuffer`, i.e. Servlet 6.0 / Boot 3 or a
  filter-wrapped stream). The request body goes the other way through the
  same means: a body with a declared length up to the 256 KiB DIRECT gate
  (other than a form or multipart body) is read from the servlet stream
  straight into the pooled request buffer, so a DIRECT request allocates no
  array of its body's size. Lower `vespera.direct.maxBufferBytes` if off-heap
  pressure matters more than the DIRECT copy savings.
- **Runtime workers**: one fixed set of async workers for the whole process
  (default: logical CPUs). `SYNC`/`DIRECT` drive their request future on the
  calling Java thread (`block_on`), so they add no worker threads. Cap the
  workers with `vespera.runtime.workerThreads` /
  `VESPERA_RUNTIME_WORKERS` when the JVM's own pools compete for the same
  cores, or when a container CPU limit is below the host CPU count.
- **Blocking threads**: `spawn_blocking` work (the multipart temp-file
  extractor, request-body pulls on the bidirectional streaming paths, user
  handlers) shares a single blocking pool capped at
  `vespera.runtime.maxBlockingThreads` /
  `VESPERA_RUNTIME_MAX_BLOCKING_THREADS` (default 512). The cap is
  process-wide, independent of the servlet pool; excess blocking work queues
  instead of spawning more threads. Idle blocking threads are reaped by
  Tokio after a keep-alive period.

## Programmatic client (`VesperaClient`)

To call the embedded Rust app from Java code — a Spring service, a
`@Scheduled` job, a message listener — without HTTP and without the proxy
controller, use `VesperaClient`. It builds the wire request with the same
codec as the proxy, dispatches it in-process and returns a `VesperaResponse`:

```java
VesperaClient client = VesperaClient.create();            // default app
VesperaResponse r = client.get("/users/42")
        .header("Accept", "application/json")
        .query("expand", "roles teams")                    // -> ?expand=roles%20teams
        .send();
r.status();                 // 200
r.header("content-type");   // case-insensitive, first value
r.bodyString();             // charset from content-type, else UTF-8
r.bodyBytes();              // owned copy (r.body() = read-only ByteBuffer view)
r.validationErrors();       // hoisted 422 errors, [] otherwise

client.post("/users").json("{\"name\":\"a\"}").send();     // raw JSON string/bytes
client.post("/upload").body(bytes, "application/octet-stream").send();
client.patch("/profile").form(Map.of("name", "Jane Doe")).send();
client.forApp("admin").get("/dashboard").send();          // named app (jni_apps!)

CompletableFuture<VesperaResponse> f = client.get("/x").sendAsync();
```

| Call | Dispatch path |
|---|---|
| `send()` | SYNC `dispatchBytes`; on a virtual thread it polls the dispatch once inline and parks on a Tokio-completed future only when the handler waits (never pins the carrier across a wait) |
| `sendAsync()` | ASYNC `dispatchAsync` (counts toward `vespera.async.maxInFlight` → `503`). The future completes on a Tokio worker: use `*Async` continuations for heavy work, or `sendAsync(executor)`. If that executor rejects the decode task (a bounded pool that is full), the response is not dropped (the handler already ran): the decode and the dependent stages run on the JDK's default async executor (the common pool) instead, and on the completing Tokio worker only if that refuses too. The decode reads the wire header only (the body is a view, never copied), so it never holds a worker for long; a blocking dependent stage can — and an executor that runs tasks on the submitting thread (`CallerRunsPolicy`) runs them on the worker. Completing the future yourself (`completeOnTimeout`, `complete`, `cancel`, `orTimeout`) cancels the native dispatch and frees its in-flight slot |
| `body(InputStream, contentType)` + `send()` | bidirectional streaming: Rust pulls the request body chunk-by-chunk (capped by `maxStreamingRequestBytes`); the response is collected in memory (a body past 1 MiB in 1 MiB chunks, copied once at the end into its exact size), up to the buffered-response cap (`vespera.limits.maxBufferedResponseBytes`, 256 MiB unless configured; a larger or endless response fails the send with `VesperaClientException`). Sent once — except that a stream the handler never read (a request answered up front, e.g. `401`) stays open and may be sent again; async only via `sendAsync(executor)` |

- **No JSON mapping.** Bodies are raw bytes or strings; the bridge never
  parses domain JSON. Use your own mapper on `bodyString()` / `bodyBytes()`.
- **Statuses are responses, not exceptions.** `4xx` / `5xx`, the `503` of a
  shut-down runtime and the `500` of a Rust panic (`r.panicked()`) are
  returned normally. Only transport failures — library not initialised,
  missing native symbol, malformed wire, a streamed body failing mid-transfer —
  throw the unchecked `VesperaClientException` (or fail the future with it).
- Header names are lower-cased; `header()` replaces, `addHeader()` joins with
  `", "` (`"; "` for `cookie`). Query names/values are percent-encoded
  (RFC 3986, UTF-8); a `?query` already in the path is kept and appended to.
  `VesperaClient.encodePathSegment(id)` encodes path segments.
- `remoteAddr("ip:port")` / `scheme("https")` fill the optional
  `remote_addr` / `scheme` wire fields (`ConnectInfo<SocketAddr>` / `Scheme`).
- `principal(VesperaPrincipal.of("alice", "ROLE_USER"))` fills the trusted
  `principal` wire field (Rust: `vespera::inprocess::Principal`); the client
  never derives it from headers.
- **Spring:** the autoconfiguration exposes a `VesperaClient` bean (default
  app; `@ConditionalOnMissingBean`), also when
  `vespera.bridge.controller-enabled=false`. It also exists in a non-web
  application (`spring.main.web-application-type=none`: a batch job, worker
  or scheduler). `VesperaBridgeCoreAutoConfiguration` owns it together with
  `vespera.bridge.native.*`, `library-name` and `shutdown-on-close` and has
  no web condition. It is created after `vespera.bridge.native.*` /
  `library-name` are applied.

```java
@Service
class ReportJob {
    private final VesperaClient vespera;
    ReportJob(VesperaClient vespera) { this.vespera = vespera; }

    @Scheduled(cron = "0 0 * * * *")
    void run() {
        VesperaResponse r = vespera.post("/reports/rebuild").json("{}").send();
        if (!r.isSuccessful()) log.warn("rebuild failed: {} {}", r.status(), r.bodyString());
    }
}
```

### Kotlin

The same JAR carries Kotlin extensions for the client (`VesperaKotlin.kt`,
package `com.devfive.vespera.bridge`) — no extra artifact. `kotlin-stdlib`
and `kotlinx-coroutines-core` are **not** dependencies of the bridge: a Kotlin
app already has the stdlib, and `sendAwait` needs
`org.jetbrains.kotlinx:kotlinx-coroutines-core` (>= 1.7) on the classpath.
Compiled with Kotlin language/API version 2.0, so Kotlin 1.9+ compilers
(Spring Boot 3.5) can consume it.

```kotlin
import com.devfive.vespera.bridge.VesperaClient
import com.devfive.vespera.bridge.get
import com.devfive.vespera.bridge.post
import com.devfive.vespera.bridge.query
import com.devfive.vespera.bridge.sendAwait

@Service
class UserService(private val vespera: VesperaClient) {
    suspend fun user(id: String): String? {
        val r = vespera.get("/users/${VesperaClient.encodePathSegment(id)}") {
            header("accept", "application/json")
            query("expand" to "roles", "flag" to null)   // -> ?expand=roles&flag
        }.sendAwait()                                     // suspends, never blocks
        return if (r.isSuccessful) r.bodyString() else null
    }

    suspend fun create(body: String) = vespera.post("/users") { json(body) }.sendAwait()
}
```

| Extension | What it does |
|---|---|
| `VesperaRequest.sendAwait()` | `sendAsync().await()`: suspends until the ASYNC dispatch completes. **Cancelling the coroutine** (`withTimeout`, a cancelled scope, a client disconnect in a coroutine controller) cancels the `CompletableFuture` and thereby the native dispatch (cancel-on-disconnect: the Rust handler is dropped, its in-flight slot released). Transport failures throw `VesperaClientException`; statuses are responses |
| `VesperaRequest.sendAwait(executor)` | `sendAsync(executor).await()` — required for an `InputStream` body (the blocking streamed upload runs on `executor`) |
| `client.get(path) { ... }` (`head` / `post` / `put` / `patch` / `delete` / `options` / `request(method, path)`) | builds the request with a `VesperaRequest.() -> Unit` block (`header`, `query`, `json`, `app`, `principal`, ...); returns the request for `send()` / `sendAwait()` |
| `query("a" to 1, "b" to null)` / `headers("x" to "y")` | vararg `Pair` helpers |

The Java client API carries [JSpecify](https://jspecify.dev) nullability
annotations (`@NullMarked` + `@Nullable`, compile-only), so Kotlin sees
`response.header("x")` / `contentType()` and `client.appName()` as `String?` and
everything else as non-null instead of platform types.

The DIRECT pooled-buffer path stays a proxy optimisation (its per-thread
buffer view would have to be copied out anyway). For full control (header-first
streaming into your own `OutputStream`, `dispatchDirect`), use the low-level
API below.

## Direct API (without the proxy controller)

For custom integrations bypassing Spring:

```java
import com.devfive.vespera.bridge.VesperaBridge;
import com.devfive.vespera.bridge.VesperaBridge.DecodedResponse;

// 1. Initialise once at startup
VesperaBridge.init("my_rust_lib");

// 2. Encode a request
byte[] wireRequest = VesperaBridge.encodeRequest(
    "POST",
    "/documents/validate",
    /* query */ null,
    Map.of("content-type", "application/json"),
    "{\"title\":\"…\"}".getBytes(StandardCharsets.UTF_8));

// 3. Dispatch through Rust
byte[] wireResponse = VesperaBridge.dispatchBytes(wireRequest);

// 4. Decode
DecodedResponse resp = VesperaBridge.decodeResponse(wireResponse);
System.out.println(resp.status());           // 200
System.out.println(resp.headers());          // { "content-type": "application/json", … }
System.out.println(new String(resp.bodyBytes())); // copies the raw response body
```

### Async dispatch (`CompletableFuture`)

```java
import java.util.concurrent.CompletableFuture;

byte[] wireRequest = VesperaBridge.encodeRequest(
    "POST", "/documents/validate", null,
    Map.of("content-type", "application/json"),
    body);

CompletableFuture<byte[]> future = VesperaBridge.dispatch(wireRequest);
// Non-blocking — the calling thread continues; the future is
// completed from a Tokio worker thread.

future.thenAccept(wireResponse -> {
    DecodedResponse resp = VesperaBridge.decodeResponse(wireResponse);
    System.out.println("Status: " + resp.status());
});

// Or block synchronously:
byte[] wireResponse = future.get();
```

Always-complete contract: the future is **always** completed with a
valid wire response, even on Rust panics or JNI conversion failures.
You will never see a dangling future (except when the VM refuses the
completing thread's attachment during VM shutdown, which no retry can fix).

**Cancellation propagates to Rust.** When the future completes
exceptionally — `future.cancel(..)`, `future.orTimeout(..)`, or your own
`completeExceptionally(..)` — the in-flight Rust handler is dropped at its
next `.await` (its DB queries, timers and other owned work stop) and its
`vespera.async.maxInFlight` slot is released at once. A normal completion
never cancels anything, and a cancel that races the completion is harmless.
The proxy's `ASYNC` mode cancels the native future when the servlet async
request ends first (Spring async timeout, container-reported error or client
disconnect). An async timeout is answered with the proxy's plain-text `503`
(`vespera: async dispatch timed out`, request id echoed), not Spring Boot's
`/error` page.

#### Client disconnects per dispatch mode

| Mode | What happens when the HTTP client goes away |
|---|---|
| `ASYNC` (`dispatchAsync`) | The native future is cancelled on async timeout / container error → the Rust handler is dropped and its in-flight slot freed. |
| `STREAMING` / `BIDIRECTIONAL_STREAMING` (all streaming natives) | The next servlet write or flush fails → Rust stops polling and drops the response body immediately (the body is flushed before it waits, so a slow producer is detected at its first pause). A handler that has not produced its response header yet is not interrupted until it does. |
| `SYNC` / `DIRECT` | Not cancellable: the handler runs on `block_on` and the disconnect is only visible when the finished response is written. Bound these with `vespera.dispatch.timeoutMillis` / `vespera.bridge.native.dispatch-timeout`. |

Every mode but `BIDIRECTIONAL_STREAMING` reads the request body before anything is dispatched. A client that goes away during that read never reaches Rust: observers see status `499`, and there is no WARN line. A body the container itself refuses (malformed chunks, a body that stalls) is reported with the status the container answered, `400` or `408`.

### Streaming dispatch (large bodies, file uploads/downloads)

```java
import java.io.ByteArrayOutputStream;

byte[] wireRequest = VesperaBridge.encodeRequest(
    "GET", "/files/large.pdf", null, Map.of(), new byte[0]);

try (ByteArrayOutputStream sink = new ByteArrayOutputStream()) {
    // Body bytes stream into `sink` chunk-by-chunk during the call.
    byte[] headerOnly = VesperaBridge.dispatchStreaming(wireRequest, sink);

    DecodedResponse meta = VesperaBridge.decodeResponse(headerOnly);
    System.out.println("Status: " + meta.status());
    System.out.println("Body size: " + sink.size());
}
```

### Bidirectional streaming (large upload + large download)

```java
import java.io.InputStream;
import java.io.OutputStream;

// Request body comes from anywhere — file, socket, HTTP stream:
try (InputStream upload = Files.newInputStream(Path.of("huge.mp4"));
     OutputStream download = Files.newOutputStream(Path.of("transcoded.mp4"))) {

    byte[] wireHeader = VesperaBridge.encodeRequestHeader(
        "POST", "/transcode", null,
        Map.of("content-type", "video/mp4"));

    byte[] respHeader = VesperaBridge.dispatchFullStreaming(
        wireHeader, upload, download);

    DecodedResponse meta = VesperaBridge.decodeResponse(respHeader);
    System.out.println("Status: " + meta.status());
    // download already contains the transcoded video.
}
```

Memory characteristics: **roughly a 256 KiB chunk buffer + a 4-slot
mpsc channel buffer** in Rust (both configurable, see below), plus
normal JVM `byte[]` chunks. A 1 GiB upload paired with a 1 GiB
download runs in low-single-digit MiB resident memory on each side.
Backpressure is enforced naturally — if axum reads slowly,
`InputStream.read()` blocks on the bounded channel.

#### Streaming tuning

The settings below are fixed for the process lifetime once the first
dispatch runs. Configuration precedence (first hit wins, then cached):

1. **Programmatic setter** — `VesperaBridge.configureStreaming(chunkBytes, channelCapacity)` (Java API, call before or after init; returns `void` for 0.5.x binary compatibility — a value the native side already fixed is logged as a warning)
2. **System properties** — `vespera.streaming.chunkBytes`, `vespera.streaming.channelCapacity`
3. **Environment variables** — `VESPERA_STREAMING_CHUNK_BYTES`, `VESPERA_STREAMING_CHANNEL_CAPACITY`
4. **Built-in defaults** — 256 KiB chunk size, 4 channel slots

| Setting | System property | Env var (fallback) | Default | Range |
|---|---|---|---|---|
| Chunk buffer size | `vespera.streaming.chunkBytes` | `VESPERA_STREAMING_CHUNK_BYTES` | 256 KiB | 4 KiB – 8 MiB |
| Request channel slots | `vespera.streaming.channelCapacity` | `VESPERA_STREAMING_CHANNEL_CAPACITY` | 4 | 1 – 1024 |
| Tokio worker threads | `vespera.runtime.workerThreads` | `VESPERA_RUNTIME_WORKERS` | logical CPUs | 1 – 1024 |
| Tokio blocking pool | `vespera.runtime.maxBlockingThreads` | `VESPERA_RUNTIME_MAX_BLOCKING_THREADS` | 512 | 1 – 8192 |
| Buffered request cap (wire header + body) → `413` | `vespera.limits.maxRequestBytes` | `VESPERA_MAX_REQUEST_BYTES` | 64 MiB | `0` = unlimited |
| Streamed request body cap → `413` | `vespera.limits.maxStreamingRequestBytes` | `VESPERA_MAX_STREAMING_REQUEST_BYTES` | `0` | `0` = unlimited |
| Buffered response cap → `500` | `vespera.limits.maxBufferedResponseBytes` | `VESPERA_MAX_BUFFERED_RESPONSE_BYTES` | 256 MiB (64 MiB under Spring) | `0` = unlimited |
| Dispatch deadline in ms → `504` | `vespera.dispatch.timeoutMillis` | `VESPERA_DISPATCH_TIMEOUT_MS` | `0` | `0` = no deadline |
| `dispatchAsync` calls in flight → `503` | `vespera.async.maxInFlight` | `VESPERA_ASYNC_MAX_IN_FLIGHT` | 4096 | `0` = unlimited |
| Concurrent upload producers (bidirectional streaming; further uploads wait for a slot) | `vespera.streaming.maxRequestProducers` | `VESPERA_MAX_STREAMING_REQUEST_PRODUCERS` | 256 | `0` = unlimited |
| Inline request-body reads before the upload producer starts (bidirectional streaming) | `vespera.streaming.inlinePulls` | `VESPERA_STREAMING_INLINE_PULLS` | 3 | `0` = off, up to 4096 (clamped with a WARNING); see the caveat below |
| DIRECT overflow stash: responses kept | `vespera.direct.stash.maxEntries` | `VESPERA_DIRECT_STASH_MAX_ENTRIES` | 4096 | 1 – 2^20 (a value outside the range is clamped with a WARNING) |
| DIRECT overflow stash: bytes kept | `vespera.direct.stash.maxBytes` | `VESPERA_DIRECT_STASH_MAX_BYTES` | 4 x the native buffered-response cap (1 GiB when unlimited) | >= 1 (clamped with a WARNING) |
| DIRECT overflow stash: TTL of an unredeemed response | `vespera.direct.stash.ttlMillis` | `VESPERA_DIRECT_STASH_TTL_MS` | 30 000 | 100 – 600 000 (clamped with a WARNING) |

A setter call or system property outside a knob's range is clamped with a WARNING naming the value in
effect; an environment variable outside it is clamped silently.

The slots actually used are further capped so that `chunkBytes x slots` stays at or below
**64 MiB** of buffered request body per stream (at least 1 slot): with the default 256 KiB
chunk every configured value up to 256 applies unchanged, but `configureStreaming(8 MiB, 32)`
runs with 8 slots, silently (no warning).

`maxRequestProducers` is also set by `VesperaBridge.configureMaxRequestProducers(n)` and by the Spring property `vespera.bridge.native.max-request-producers`; the stash ceilings by `vespera.bridge.native.direct-stash-max-entries` / `direct-stash-max-bytes` / `direct-stash-ttl`; the limits, the deadline, the in-flight cap and the runtime sizes by `VesperaBridge.configureLimits(...)`, `configureDispatchTimeout(ms)`, `configureAsyncMaxInFlight(n)`, `configureRuntime(workers, maxBlocking)` and the `vespera.bridge.native.*` properties [above](#1-tweak-via-applicationyml).

`streaming.inlinePulls` (default `3`) caps how many request-body reads of a bidirectional dispatch run inline on the calling thread before the upload producer takes over. The default covers a body of up to two chunks, so small uploads never start the producer. A higher value applies only to bodies that declare `Content-Length`, and `0` turns the inline path off. It is set by `VesperaBridge.configureStreamingInlinePulls(n)` (before or after `init`; negative = untouched), the system property `vespera.streaming.inlinePulls`, the environment variable `VESPERA_STREAMING_INLINE_PULLS`, or the Spring property `vespera.bridge.native.streaming-inline-pulls`. **Caveat:** an inline read blocks the calling thread inside the body read, so a timer the handler races against a body read (`tokio::time::timeout` around a read, a `select!` against a sleep) cannot fire while the host source blocks. Raise the cap only when handlers do not time their own body reads. A dispatch timeout turns inline reads off.

Whether a non-empty request body without `Content-Type` is given `content-type: application/json` (default `true`) is set the same way: `VesperaBridge.configureDefaultJsonContentType(boolean)` > `-Dvespera.request.defaultJsonContentType=true|false` > `VESPERA_DEFAULT_JSON_CONTENT_TYPE` > `true`; Spring: `vespera.bridge.native.default-json-content-type`. Set it to `false` for browser-facing apps (see *Spring Security*, "`Json<T>` is no CSRF defence here").

**Java API** — call before `VesperaBridge.init(...)` for guaranteed precedence:

```java
// Configure streaming parameters before init
VesperaBridge.configureStreaming(
    131072,  // chunkBytes: 128 KiB (must be within 4 KiB – 8 MiB)
    32       // channelCapacity: 32 slots (must be within 1 – 1024)
);
VesperaBridge.init("my_rust_lib");
```

When called before `init()`, values are stored as pending and applied
immediately after the native library loads, **before any dispatch can
occur**. This ensures the programmatic setter beats system properties
and environment variables (Rust-side precedence: setter > env > default).

When called after `init()`, the native library is already loaded and
values are applied immediately (still beats env vars, but system
properties may have already been read during init).

Throws `IllegalArgumentException` if `chunkBytes` is outside [4096, 8388608] or
`channelCapacity` is outside [1, 1024].

**System properties** — set before `VesperaBridge.init(...)`:

```bash
java -Dvespera.streaming.chunkBytes=131072 \
     -Dvespera.streaming.channelCapacity=32 \
     -jar app.jar
```

**Environment variables** — fallback when no system property is set:

```bash
export VESPERA_STREAMING_CHUNK_BYTES=131072
export VESPERA_STREAMING_CHANNEL_CAPACITY=32
java -jar app.jar
```

The worker-thread knob caps Rust's shared Tokio runtime — useful when
the JVM's own pools (Tomcat request threads, virtual-thread carriers)
compete with Tokio for the same cores, or when a container CPU limit
is lower than the host's logical CPU count.

Larger chunks reduce the per-chunk JNI crossing cost (one
`SetByteArrayRegion` + one `OutputStream.write` per chunk) at the
price of per-stream memory — 256 KiB is a reasonable ceiling for
throughput-oriented deployments.

### Server-side response streaming (servlet `OutputStream`)

Stream the Rust body straight into the servlet response with
`dispatchStreamingWithHeader`. Its header callback runs exactly once,
before the first body byte, so the Rust status and headers (a `404`
JSON error, a `500` panic wire, the real `Content-Type`) are committed
to the response instead of being replaced by a hard-coded `200`. The
body is never held in memory; chunks go to the servlet `OutputStream`
as Rust produces them:

```java
@GetMapping("/download/{name}")
public void download(@PathVariable String name, HttpServletResponse response)
        throws IOException {
    byte[] wireReq = VesperaBridge.encodeRequest(
        "GET", "/files/" + name, null, Map.of(), new byte[0]);

    VesperaBridge.dispatchStreamingWithHeader(wireReq,
        headerBytes -> applyRustHeader(response, VesperaBridge.decodeResponse(headerBytes)),
        response.getOutputStream());
}

private static void applyRustHeader(HttpServletResponse response, DecodedResponse meta) {
    response.setStatus(meta.status());
    for (Map.Entry<String, Object> header : meta.headers().entrySet()) {
        if (header.getValue() instanceof List<?> values) {
            values.forEach(v -> response.addHeader(header.getKey(), String.valueOf(v)));
        } else {
            response.addHeader(header.getKey(), String.valueOf(header.getValue()));
        }
    }
}
```

This writes Rust's status and headers verbatim. Hop-by-hop and
proxy-owned headers are not filtered here; the `VesperaProxyController`
applies `HeaderPolicy` for that.

### Binary upload / download

The wire format carries bytes verbatim — no base64, no transcoding. A multipart file upload reaches the Rust `axum::extract::Multipart` extractor byte-for-byte (through the Spring proxy too — see [Multipart uploads](#multipart-uploads)):

```java
byte[] pdf = Files.readAllBytes(Path.of("report.pdf"));
byte[] wire = VesperaBridge.encodeRequest(
    "POST", "/upload", null,
    Map.of("content-type", "application/octet-stream"),
    pdf);
DecodedResponse resp = VesperaBridge.decodeResponse(
    VesperaBridge.dispatchBytes(wire));
assert Arrays.equals(pdf, resp.bodyBytes()); // exact round-trip (copy on demand)
```

A Rust handler returning a binary response (e.g. `image/png`) flows the same way, for **every** content type: the wire header already carries the exact `Content-Type`, and no `HttpMessageConverter` (or `ResponseBodyAdvice` of yours) is involved in any mode — `SYNC` / `DIRECT` / `STREAMING` write status, headers and body straight to the `HttpServletResponse`, and so does the autoconfigured `VesperaAsyncResponseBodyAdvice` for `ASYNC`. Headers a servlet filter set (a session or CSRF `Set-Cookie`, `Vary`) are therefore sent next to Rust's in every mode (the defaults of Spring Security, `Cache-Control` for one, only when Rust sent no such header), a Rust response without a `Content-Type` has none (Spring's content negotiation cannot invent one from `Accept` — a browser would otherwise get `text/html`), Spring never adds `Content-Disposition: inline;filename=f.txt` for URLs such as `/files/report.pdf`, and a Rust `200` with `ETag` / `Last-Modified` is never turned into Spring's `304` / `412` (Rust owns conditional requests in every mode). A malformed request `Content-Type` reaches Rust too (the proxy mapping declares no `consumes`, so Spring never answers `415`). Register that `@ControllerAdvice` bean yourself if you wire `VesperaProxyController` without the autoconfiguration. (Before 0.2.1 text-like content types were delivered as `ResponseEntity<String>`; that path was dropped because it forced a redundant UTF-8 decode→re-encode round-trip.)

## Multipart uploads

Spring Boot registers a `StandardServletMultipartResolver`, and `DispatcherServlet` resolves multipart requests **before** it picks a handler: `getParts()` drains the servlet stream into temp files and enforces `spring.servlet.multipart.max-file-size` / `max-request-size` (1 MB / 10 MB by default). Through the proxy that meant an empty body for Rust (or a `413` from Spring for any file over 1 MB).

The bridge therefore wraps the `multipartResolver` bean — Spring Boot's or one you define under that name — in a `VesperaProxyMultipartResolver` (`vespera.bridge.multipart-passthrough=true`, the default). For a multipart request it asks the handler mappings who will serve it: when that is the Vespera proxy (`include-patterns` / `exclude-patterns` and more specific Spring mappings are honoured), it reports *not multipart*, so the raw body and the original `Content-Type` (with its boundary) reach the Rust `Multipart` / `TypedMultipart` extractor byte-for-byte in every dispatch mode, and Spring's multipart size limits do not apply (Rust's own limits do — axum's `DefaultBodyLimit`, `vespera.bridge.native.max-request-bytes` / `max-streaming-request-bytes`). Every other request — a `@PostMapping` taking a `MultipartFile`, error pages — goes to the wrapped resolver unchanged, limits included. Multipart requests pay one extra handler lookup.

Things that still parse the body before the proxy, and how the proxy reacts:

- **Something consumed it anyway** — Spring's `MultipartFilter`, a filter calling `getParts()` or `getParameter()` (the container parses multipart bodies for parameters too: `CsrfFilter` without the token header, `HiddenHttpMethodFilter`), or a `@RequestMapping(params = ...)` condition evaluated for the request. A multipart body cannot be rebuilt faithfully (preamble, part-header spelling, size-limited parts), so instead of forwarding an empty body the proxy answers `500` `vespera: the multipart request body was consumed before the proxy could forward it (...)` and logs one WARN naming the usual causes. Exclude the proxied paths from that filter (or send the CSRF token as a header).
- **A resolver under another bean name / a BYO controller** (`controller-enabled=false`) is not wrapped; build one yourself with `new VesperaProxyMultipartResolver(delegate, request -> ...)`.
- **`multipart-passthrough=false`** restores Spring's parsing for every request; proxied multipart requests are then answered `500` as above.

WebFlux is unaffected: it only parses multipart data when something calls `exchange.getMultipartData()`, which the reactive proxy never does (nor Spring Security's `CsrfWebFilter`, unless you enable `tokenFromMultipartDataEnabled`).

## VesperaProxyController behaviour

`@RequestMapping("/**")` catches every HTTP request, regardless of method or content type, and:

1. Collects all incoming headers (lowercased keys), minus hop-by-hop headers and the app-selection header. The `:authority` of an HTTP/2 request is forwarded as `host`.
2. Asks the configured `DispatchModeResolver` which mode serves this request (default since 0.2.0: `SmartDispatchModeResolver` — an event-stream / NDJSON `Accept` streams (`STREAMING`, or `BIDIRECTIONAL_STREAMING` over the SYNC gate), DIRECT for small/bodyless safe requests and (since 0.10.0, SYNC on a virtual thread) small unsafe requests, BIDIRECTIONAL_STREAMING for everything else; opt out with `vespera.bridge.dispatch-mode=bidirectional-streaming`).
3. For `SYNC` / `ASYNC` / `STREAMING` / `DIRECT` modes the body is read into `byte[]` first (provably bodyless requests — `Content-Length: 0`, or no `Content-Length` and no `Transfer-Encoding` (HTTP/1.x: any method; HTTP/2: a safe `GET` / `HEAD` / `OPTIONS` whose stream already ended), e.g. the small safe GETs the SmartDispatch resolver routes through DIRECT — skip the read and reuse a shared empty array), then encoded via `VesperaBridge.encodeRequest(...)` and dispatched through the matching native method.
   - **Form bodies consumed by Spring.** Spring's `FormContentFilter` (PUT/PATCH/DELETE) and any earlier `getParameter()` call (e.g. Spring Security's `CsrfFilter`, POST) drain an `application/x-www-form-urlencoded` body into request parameters before the proxy runs. When the stream comes back empty/short, the proxy rebuilds the body from `getParameterMap()` minus the query-string parameters (re-encoded in the charset it was decoded with) and forwards the matching `Content-Length`, so a Rust `Form<T>` extractor still sees every field. Form requests a resolver routes to `BIDIRECTIONAL_STREAMING` are served as `STREAMING` (request buffered, response streamed) for the same reason. `FormContentFilter` itself is left enabled for the host app. Values are grouped per name (`a=1&b=2&a=3` arrives as `a=1&a=3&b=2`).
   - **Bodies replaced by a filter** (request decompression). A body longer than the `Content-Length` the filter left on the request is forwarded whole, with its real length (`BIDIRECTIONAL_STREAMING`: with the declared one). A body that ends before the declared length is refused in every mode, because it looks the same as one the filter consumed: the proxy answers `400`, and with `BIDIRECTIONAL_STREAMING` the handler's body read fails. A filter that makes bodies shorter must hide the original length (`getContentLength()`, `getContentLengthLong()` and the header).
4. Buffered responses are parsed straight from the wire response via the allocation-lean `WireHeaderReader` (status + headers); the `Content-Type` header is carried verbatim for **every** content type, so no text/binary branching is needed. `SYNC`, `STREAMING` and `DIRECT` write status/headers and body straight to the servlet response. `ASYNC` returns a `DeferredResult<ResponseEntity<?>>`; during the async dispatch `VesperaAsyncResponseBodyAdvice` makes the same servlet calls (without that advice the entity's body is a zero-copy `InputStreamResource` view of the wire tail, written by Spring).
   - **Multipart bodies are never parsed by Spring** for proxied requests (see [Multipart uploads](#multipart-uploads)); one that something else consumed first is answered `500` instead of being forwarded empty.
5. `BIDIRECTIONAL_STREAMING` hands Rust a gated wrapper of the servlet `InputStream`. A handler that returns without draining the request body can leave the Rust request producer parked in `read()` (it is detached after a bounded join); once the native call returns, the gate makes every further read return `-1` without touching the servlet stream, and if a read was still in flight the proxy sets `Connection: close` (when the response is not committed yet; otherwise best effort — the container sees that read finish on its own) so a keep-alive connection is never reused at an unknown stream position.

## Operability

### Client address, scheme and servlet path

The proxy forwards the servlet request's remote address (`ip:port`, IPv6 bracketed) and scheme (`http` / `https`) as the optional wire fields `remote_addr` / `scheme`. Rust handlers read them with `ConnectInfo<SocketAddr>` and `Extension<http::uri::Scheme>` exactly like under `axum::serve` (configure Tomcat `RemoteIpValve` / `server.forward-headers-strategy` so they reflect the real client behind a load balancer). The forwarded path is application-relative: the context path and a prefix servlet mapping (`spring.mvc.servlet.path=/v1` → `/v1/users` arrives as `/users`) are stripped, and `;` path parameters (`;jsessionid=...`, matrix variables) are dropped from every segment. The WebFlux proxy forwards the same path: `spring.webflux.base-path` and the `;` path parameters are removed.

**Trust model for `X-Forwarded-*`.** `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto` and `X-Forwarded-Port` are ordinary request headers: the proxy forwards them to Rust unchanged, next to the trusted `remote_addr` / `scheme` fields. A client can send any value for them unless something in front of the application strips or rewrites them, such as Spring's `ForwardedHeaderFilter` (`server.forward-headers-strategy`) behind a trusted load balancer, or the load balancer itself. The proxy does not change behaviour based on them. Rust handlers should take the client address from `ConnectInfo<SocketAddr>` and the scheme from `Extension<http::uri::Scheme>`, and treat the `X-Forwarded-*` headers as hints only, never as an authorization input.

### Request id

```yaml
vespera.bridge.request-id:
  enabled: true          # default
  header: X-Request-Id   # default
```

An incoming id (1–128 visible ASCII characters) is reused, otherwise a random UUID is generated. It is forwarded to Rust in the same header, echoed on the response (unless the Rust response already sets that header), put in the SLF4J MDC as `requestId` while the request is dispatched, and included in WARN logs and `DispatchEvent`s.

### Errors written by the proxy

Errors the proxy produces itself (unknown app 404, buffered body too large 413, buffered response too large 500, async backpressure 503, WebFlux streaming capacity exhausted 503, native library not initialized 503) are written directly as `text/plain; charset=utf-8` with the message as body, the same shape as the Rust `error_wire` responses, instead of going through Spring's `/error` page (whose shape depends on `Accept`). An unexpected exception, and a DIRECT overflow with `direct-retry-on-overflow=false`, is answered with the fixed body `vespera dispatch failed` — its message and stack trace (for an overflow: the required size and the BIDIRECTIONAL_STREAMING hint) go only to the WARN log, tagged with the request id the response echoes — so internals (hosts, paths, SQL) never reach clients. A request body that a servlet filter cannot read (a corrupt gzip body, a store that dropped its connection) is such an exception; the client is still connected and gets this `500`. Writing such an error discards the buffered body and only the headers the proxy itself set; headers servlet filters set before the proxy ran (CORS, security headers, cookies) are kept.

If the native library was never loaded (`VesperaBridge.init` not called, or it failed), every proxied request is answered `503 vespera native library is not initialized` instead of escaping as an `UnsatisfiedLinkError` (whitelabel 500), and a WARN is logged once at startup.

### Health indicator

With Spring Boot Actuator on the classpath (Boot 4 `spring-boot-health` or Boot 3.5 `spring-boot-actuator` — both optional dependencies of the bridge), the `vespera` health indicator is registered: `UP` once the native library is loaded, `DOWN` (`reason: native library not initialized`) before that, `OUT_OF_SERVICE` after `VesperaBridge.shutdown(...)`. Its details carry `bridgeVersion` and the reported `nativeVersion`. Disable it with `management.health.vespera.enabled=false`. Like Boot's own indicators it also follows `management.health.defaults.enabled=false` while `management.health.vespera.enabled` is unset (the vespera key wins when set); see it at `/actuator/health/vespera` (with `management.endpoint.health.show-details`).

### Panics, 5xx and metrics

A Rust panic answers `500` with `"panicked":"true"` in the response wire `metadata` (`DecodedResponse.metadata().get("panicked")`). Every dispatch that ends in a panic or a `5xx` is logged at WARN with method, path, app, mode, status, latency and request id. For metrics or tracing, register `DispatchObserver` beans; each is called once per request with a `DispatchEvent(app, mode, method, path, status, durationNanos, panicked, requestId)` (observer exceptions are logged and swallowed; observers and the WARN log run with the request id in the MDC, also for `ASYNC` completions on the response executor). When Micrometer is on the classpath and a `MeterRegistry` bean exists (e.g. Spring Boot Actuator), a `MicrometerDispatchObserver` is autoconfigured: timer `vespera.bridge.dispatch` tagged `app`, `mode`, `status` and `outcome` (`SUCCESS`, `CLIENT_ERROR`, `SERVER_ERROR`, `PANIC`, ...); timers are cached per tag combination. Micrometer stays an optional dependency.

The app name is client-controlled (`X-Vespera-App`), so it is **never reported verbatim**: `DispatchEvent.app()`, the `app` tag and the WARN log carry `_default`, an app listed in `vespera.bridge.exposed-apps`, an app Rust has answered from one of its handlers before (a status below 400, a 4xx other than 400/404/408/413/431, a 5xx other than 503, or a panic — answers Rust's app resolution never produces; a 503 is excluded because the shut-down runtime and the async in-flight cap answer it before app lookup; at most 256 learned names), or `UNKNOWN` (names rejected by the allowlist, invalid names, unregistered names). Random header values therefore cannot create unbounded metric series. An `ASYNC` request that hits Spring's async timeout is reported once with status `503` (what the client received); the late native result is discarded.

### Redeploy, class loaders and shutdown

```yaml
vespera.bridge:
  library-name: my_rust_lib   # VesperaBridge.init(...) during context startup (if not already loaded)
  shutdown-on-close: false    # default; true = stop the Rust runtime when the context closes
  shutdown-timeout: 10s
```

- A JVM can load a native library through **one class loader only**, and it is never unloaded. Loading it again from a redeployed web app fails with `UnsatisfiedLinkError: ... already loaded in another classloader`; the bridge rethrows it with guidance. On servlet containers that redeploy or host several apps, put `vespera-bridge` and the library in the container's shared lib (e.g. Tomcat `$CATALINA_BASE/lib`) or run one deployment per JVM, and restart the JVM to pick up a new native build.
- `VesperaBridge.shutdown(Duration)` stops the shared Tokio runtime and returns `false` if it was already shut down (or the library is not loaded). New dispatches answer `503` at once; in-flight dispatches of every mode are drained for up to the timeout, then the runtime stops — an `ASYNC` dispatch still pending completes its future with a `503` wire, and cron jobs stop. Called from a Tokio worker (an inline `CompletableFuture` continuation) it returns immediately and finishes in the background. It is one-way: the runtime cannot be restarted in the same process. Registered apps and the loaded library stay in memory.
- `shutdown-on-close` only acts when the library was loaded by `library-name` (the autoconfiguration owns it); a library you initialised yourself is never shut down by Spring.
- **Several contexts in one JVM** (cached test contexts, a parent and a child context, a context closed with `@DirtiesContext`) share the one native runtime. Every context that applied `vespera.bridge.native.*` holds a lease on it, released when the context closes (the `vesperaBridgeNativeSettings` bean's destroy). The owning context's `shutdown-on-close=true` stop is deferred while another context is still open and runs when the last one closes, so a context that closes first never answers `503` to the contexts still running. Only the last close stops the runtime, with the owner's `shutdown-timeout`. The bean is `vesperaBridgeNativeSettings` (the separate `vesperaBridgeShutdown` bean no longer exists).
- **Per-thread direct buffers on context close.** In a **WAR** deployment (the container's worker threads outlive the context) the autoconfigured `VesperaBridgeThreadLocalCleanup` request listener clears a worker's buffers as each request ends once the context closes, as before. On an **embedded** server (since 0.10.0) no `ServletRequestListener` is registered — with one, Tomcat builds a `ServletRequestEvent` per request and a `ServletRequestAttributeEvent` per request-attribute change for every request of the application — and the server's worker threads stop with the context anyway: the close clears the closing thread, and each **proxied** request finishing after the close clears its thread (other threads keep their buffers until the server's pool stops them). Declare a `VesperaBridgeThreadLocalCleanup` bean to get the listener on an embedded server too. `clear-threadlocals-after-request=true` is unchanged: its filter clears after every request in both deployments. **When the embedded server's worker threads outlive the context** — a shared long-lived `Executor` handed to the connector (`TomcatConnectorCustomizer`, a Jetty / Undertow worker pool shared between servers), several contexts behind one server, or an in-place context restart (Spring Cloud `/actuator/restart`, devtools) — a worker that serves no proxied request after the close keeps its buffers (two direct buffers of 8–16 KiB, grown ones up to `vespera.direct.maxRetainedBytes`, plus small heap scratches) for as long as the thread lives. Restore the per-request cleanup there with `@Bean VesperaBridgeThreadLocalCleanup vesperaBridgeThreadLocalCleanup() { return new VesperaBridgeThreadLocalCleanup(); }` (each worker is cleared as its next request ends once the context closed; the cost is the per-request listener events described above), or with `clear-threadlocals-after-request=true` (clears after every request, so `DIRECT` reallocates its buffers per request).

## Release profile

The `[profile.release]` in vespera's own workspace `Cargo.toml` (`lto = "fat"`, `codegen-units = 1`, `strip = "debuginfo"`) builds vespera's demo and benchmarks; Cargo applies a profile only from the workspace that builds the artifact, so it does **not** apply to your own cdylib. The published dispatch numbers are measured with those settings; add the same block to your crate's (or your workspace's) `Cargo.toml` to match them:

```toml
[profile.release]
lto = "fat"
codegen-units = 1
strip = "debuginfo"
```

**Do not set `panic = "abort"`** in the profile that builds the cdylib. A handler panic is normally caught at the JNI boundary (`catch_unwind`) and answered as a `500` with `"panicked":"true"` metadata; with `panic = "abort"` there is no unwinding, so `catch_unwind` cannot run and any panic in a handler, extractor or middleware aborts the whole host process, the JVM included. The same applies to the C ABI (`ffi_app!`).

**Binary size: `regex` engines.** With the default `validation` feature, vespera depends on `regex` with its Unicode tables and the `perf-literal`, `perf-onepass`, `perf-backtrack`, `perf-cache` and `perf-inline` engines, chosen for `#[schema(pattern = "...")]` matching speed (the lazy DFA, `perf-dfa`, stays off). They are compiled into every build with `validation` and linked into a binary as soon as one schema uses `pattern` (the linker drops the regex code nothing calls). There is no knob to trade them for size: Cargo features are additive, so your `Cargo.toml` cannot turn off a feature vespera enables, and `lto` / `strip` / `opt-level = "s"` shrink but do not remove them. The only way out is `default-features = false` without `validation`, which also drops `Validated<T>` and the generated `garde::Validate` impls.

### mimalloc tuning (untested guidance)

> **Untested guidance.** Nothing below is measured or exercised by vespera's CI; it lists knobs the bundled allocator already reads, for you to evaluate on your own workload.

With the default `mimalloc` feature (and `jni`), the cdylib's Rust allocations go through mimalloc (`libmimalloc-sys` 0.1.49 builds mimalloc **v3.3.2** unless its `v2` feature is enabled; the JVM heap is unaffected). mimalloc reads `MIMALLOC_<OPTION>` environment variables of the process once, at its first allocation, so they must be set in the JVM's environment before it starts (not as `-D` system properties). Knobs that may matter next to a JVM:

| Variable | Default (v3) | Effect |
|---|---|---|
| `MIMALLOC_PURGE_DELAY` | `1000` (ms) | how long freed memory stays committed before it is returned to the OS; lower trades CPU for a smaller RSS between bursts (`0` = purge at once, `-1` = never) |
| `MIMALLOC_PURGE_DECOMMITS` | `1` | purge by decommitting (`MADV_DONTNEED` on Linux) instead of resetting |
| `MIMALLOC_ARENA_EAGER_COMMIT` | `2` (only on overcommitting OSes, i.e. Linux) | commit whole arenas up front |
| `MIMALLOC_ARENA_RESERVE` | 1 GiB on 64-bit | address space reserved per arena (virtual, not RSS) |
| `MIMALLOC_RESERVE_OS_MEMORY` | `0` | reserve this much OS memory at start (`512MiB` style sizes) |
| `MIMALLOC_ALLOW_LARGE_OS_PAGES` | `0` | use large (2 MiB) OS pages |
| `MIMALLOC_USE_NUMA_NODES` | `0` (all) | use at most N NUMA nodes |
| `MIMALLOC_SHOW_STATS` / `MIMALLOC_VERBOSE` / `MIMALLOC_SHOW_ERRORS` | `0` | print statistics at exit / diagnostics / errors to stderr |

See the mimalloc documentation (`docs/environment` in its repository) for the full list; option names and defaults differ between v2 and v3.

## Native library loading

`VesperaBridge.init("crateName")` tries two paths in order:

1. **Bundled** — looks up `native/{os}-{arch}/{libname}` inside the running JAR's classpath. If present, it is extracted **content-addressed** to `<dir>/vespera-native-<sha256-prefix>/<libname>` and loaded via `System.load`. `<dir>` is the first of: system property `vespera.native.dir`, environment variable `VESPERA_NATIVE_DIR`, or the per-user default `<java.io.tmpdir>/vespera-<user.name>` (sanitized to `[A-Za-z0-9._-]`; a name that is not already a plain token, is blank, or already ends in `-<8 hex>` gets a `-<8 hex>` suffix: the first 8 hex digits of the SHA-256 of the raw name, so two accounts whose sanitized names collide, such as `john smith` and `john_smith`, never share a directory, and a plain name cannot equal another account's suffixed one). A restart reuses the existing file when its SHA-256 matches the bundled library (no new copy per JVM start, nothing left to clean up on exit); a new extraction is written to a temp file in that directory and published with an atomic rename, so concurrent JVMs never load a half-written file. The bytes are hashed while they are written; `-Dvespera.native.verifyExtractedDigest=true` also reads the new file back and compares it before the rename. Point `vespera.native.dir` at an exec-permitted, persistent directory when `/tmp` is mounted `noexec` (or is wiped). Setting `vespera.native.dir` (or `VESPERA_NATIVE_DIR`) is enough on its own when `java.io.tmpdir` is missing or read-only (read-only root file system containers): the current user is worked out without it, and only the fallback for a directory that fails verification (below) uses `java.io.tmpdir`. On Windows the JVM hands library paths to the system in the ANSI code page: when the user name has characters outside it, the load error says so, and an ASCII-only `vespera.native.dir` solves it. Older bridge versions left `vespera-<random>.(dll|so|dylib)` copies in `java.io.tmpdir`; those older than one hour are removed best-effort on load (files still in use are skipped) — disable with `-Dvespera.native.cleanupLegacy=false`. Directories of other library builds (`vespera-native-<other hash>`) are removed once no JVM has loaded from them for 30 days (`-Dvespera.native.unusedDays=<n>`, `0` disables; `-Dvespera.native.cleanupLegacy=false` disables every cleanup). A directory a running JVM loaded from is never removed: that JVM holds a file lock on `.vespera-in-use` there, and on Windows a loaded DLL cannot be deleted anyway. Only directories this user owns, holding only this user's regular files, are touched. All cleanup runs on a low-priority daemon thread after the load, never inside `init`.

   **Directory safety (POSIX).** The base and hash directories are created with mode `0700` and, before a cached copy is trusted, verified to be real directories (symbolic links are rejected), owned by the current user, and not group- or other-writable; an explicit `vespera.native.dir` / `VESPERA_NATIVE_DIR` is subject to the same checks. The extracted library is made owner read/execute only (`0500`). If verification fails — for example a squatted, shared (`1777`-style) or symlinked directory — the library is extracted into a fresh private `vespera-native-fresh-*` temp directory for this JVM only (no reuse, removed on exit where possible) and a warning is logged. **Directory safety (Windows / non-POSIX).** The same guarantee comes from the owner and the ACL. The base and hash directories are created with full control for this account, `SYSTEM` and `Administrators` only, whatever the parent hands down (`C:\Windows\Temp`, where services run, lets every user add files). Before a cached copy is trusted they must be real directories (no symbolic link or junction), and their owner and everyone their ACL grants write-like rights (`WRITE_DATA`, `APPEND_DATA`, `DELETE_CHILD`, `DELETE`, `WRITE_ACL`, `WRITE_OWNER`) must be the account the process runs as or one that administers the machine: `SYSTEM`, `Administrators` (the owner of what an elevated process creates) or `TrustedInstaller`. Inherit-only entries, `DENY` entries, `OWNER RIGHTS`, app-container SIDs and a grant to an account that no longer resolves, when inherited from the parent, are ignored. A predictable directory that fails this — e.g. one another user created first under a shared `java.io.tmpdir` to plant a DLL — is not reused: the library is extracted into a fresh, randomly named `vespera-native-fresh-*` temp directory for this JVM and a warning is logged. A file system without ACLs gets the same fallback.
2. **Fallback** — `System.loadLibrary("crateName")` searches `java.library.path`.

**Digest sidecar.** The Gradle plugin bundles `native/{os}-{arch}/{libname}.sha256` next to each library, in the fat JAR and in the per-platform native jars: the `sha256sum` line plus a second line `# vespera-native size=<bytes> crc32=<8 hex>`. With it, a warm start checks the cached copy against that digest without inflating and hashing the bundled resource again, and a fresh extraction reads the resource once; the extracted file is still hashed and must match before it is loaded. The sidecar is trusted only against the size and CRC-32 the JAR records for the library entry: if the library was signed, stripped or repackaged (a shaded-jar merge) after the sidecar was written, the bridge logs a WARNING and hashes the library the JAR actually holds instead of loading a previous build's cached copy or failing the start — regenerate the sidecar after the last step that rewrites the library. A sidecar without the second line (an older plugin) still works: the CRC-32 of the copy is then checked against the entry's while it is hashed. On a directory class path (`bootRun`, an IDE) there is no entry metadata, so the sidecar is not used and the file is hashed. Without a sidecar (a hand-built jar) the resource is hashed as before.

The bundled lookup is a plain classpath resource lookup, so the library may come from the application jar or from any per-platform native jar on the runtime classpath (`myapp-native-0.1.0-linux-x86_64.jar`, see [Per-platform native jars](#per-platform-native-jars-publish-once-per-platform-consume-one)). When neither path works, the `UnsatisfiedLinkError` names the host platform, the paths tried, the platforms the classpath **does** bundle the library for (e.g. `the classpath bundles libmy_app.so only for [macos-aarch64, windows-x86_64]` — the deployment is missing its platform's jar), or the other `native/<platform>/` libraries found when the `init` name matches none, followed by the `java.library.path` failure.

**musl vs glibc (Linux).** A glibc `.so` cannot be loaded into a musl JVM (Alpine) and vice versa, so musl builds live under their own `native/linux-<arch>-musl/` folder. On Linux the bridge detects the libc the JVM itself is linked against from `/proc/self/maps` (no process is spawned; a mapped `ld-musl-*` means musl) — falling back, without `/proc`, to "`/lib/ld-musl-*` exists and no `ld-linux*` loader does" — and can be forced with `-Dvespera.native.libc=musl|glibc`. On musl it tries `native/linux-<arch>-musl/` first and only when no musl library is bundled loads `native/linux-<arch>/` with a WARN (that load most likely fails); glibc JVMs only ever look at `native/linux-<arch>/`. Build the musl library with a `*-linux-musl` Rust target (a cdylib needs `RUSTFLAGS="-C target-feature=-crt-static"`).

The platforms CI builds and tests are `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64` and `windows-x86_64` (the glibc Linux JVM and the Windows/macOS hosts), and `linux-x86_64-musl` on an Alpine JVM (JDK 17). The loader-failure diagnostics also probe `windows-aarch64`, `windows-x86`, `linux-arm`, `linux-riscv64`, `linux-ppc64le` and `linux-s390x`, and the Gradle plugin accepts `windows-<arch>`, `macos-<arch>` and `linux-<arch>` (or `linux-<arch>-musl`) target keys only when the arch segment is one of the JVM `os.arch` values the loader looks up: `x86_64`, `aarch64`, `x86`, `arm`, `riscv64`, `ppc64le`, `ppc64`, `s390x`, `loongarch64`, `sparc`, `sparcv9`, `mips64el`, `mips64`, `mipsel` or `mips` (for example `linux-loongarch64` or `linux-ppc64`). It rejects ABI and libc words in that segment (`musl`, `gnu`, `gnueabihf`, `msvc`, ...), the alias spellings the loader never looks up (`amd64`, `arm64`, `armv7`, ..., with the spelling to use), and any other arch (for example `windows-x64` or `linux-unknown`) at configuration time; other OS names fail there too. None of those are built or tested by CI. Place the cdylib at `src/main/resources/native/{platform}/` to bundle it, or let the [vespera-bridge Gradle plugin](#one-line-setup-via-the-gradle-plugin-recommended) (`vespera { ... }`) build and place it, as the demo's [`build.gradle.kts`](../../examples/rust-jni-demo/java/demo-app/build.gradle.kts) does.

## GraalVM native image

The JAR ships GraalVM reachability metadata under `META-INF/native-image/kr.devfive/vespera-bridge/`, which `native-image` picks up from the classpath on its own (no flags, no agent run, nothing to copy):

| File | Registers |
|---|---|
| `jni-config.json` | Everything the Rust side looks up through JNI: `InputStream.read(byte[])` / `close()`, `OutputStream.write(byte[],int,int)` / `flush()`, `Consumer.accept`, `CompletableFuture.complete` (streaming and async callbacks), the methods of `WebSocketTunnel`, the `(String)` constructors of the exceptions it throws (`IOException`, `IllegalArgumentException`, `RuntimeException`, `VesperaStreamAbortedException`), and every JDK class the `jni` crate binds internally (`Throwable`, `Thread`, `Class`, `ClassLoader`, its exception types, ...) with all public members — its bindings resolve every member on first use, and a single missing one recurses inside its own error handling until the request thread overflows its stack. |
| `resource-config.json` | Bundled libraries `native/<platform>/<lib>` and `vespera-bridge.properties`. |
| `reflect-config.json` | `Thread.isVirtual()` (looked up reflectively; the bridge targets Java 17). |

With Spring Boot, the autoconfigurations also contribute Spring AOT hints via `@ImportRuntimeHints`: `VesperaBridgeRuntimeHints` (servlet only) for the proxy handler method the CORS preflight mapping resolves by reflection and for the stream classes of Tomcat and Jetty that take a direct buffer without a copy, and `VesperaSpringdocRuntimeHints` (springdoc integration) for `VesperaOpenApiDocsController#openApi(String)`, which group mode registers programmatically (without it a native image fails at startup with `NoSuchMethodException`), and for the swagger `Json31.mapper()` / `ObjectMapper#readValue(byte[], Class)` / `#writeValueAsString(Object)` methods merge mode reaches through method handles (Jackson 2 or 3, whichever is present). The WebFlux proxy and the forwarded principal with its authorities need none. So a Spring Boot app that already builds natively only needs the `org.graalvm.buildtools.native` plugin:

```kotlin
plugins {
    id("org.springframework.boot") version "4.2.1"
    id("org.graalvm.buildtools.native") version "1.1.21"   // the version Spring Boot manages
    id("kr.devfive.vespera-bridge") version "0.11.0"
}
```

```bash
# JAVA_HOME = GraalVM for JDK 25 (Spring Boot 4) / GraalVM for JDK 17+ (Spring Boot 3.5)
./gradlew nativeCompile
./build/native/nativeCompile/my-app
```

The repository's demo apps build the same way (`./gradlew -PnativeImage :demo-app:nativeCompile`, and `:demo-reactive-app:nativeCompile` for WebFlux, in `examples/rust-jni-demo/java`); `scripts/native-image-smoke.sh` drives every dispatch mode against the executable, and the manual `Native Image` workflow (`.github/workflows/native-image.yml`) builds and runs both on ubuntu.

**Limitations**

- **The Rust library stays a separate file.** A native image cannot statically link a JNI cdylib: `VesperaBridge.init` extracts the bundled `native/<platform>/` library (embedded as a resource) and `System.load`s it exactly as on the JVM, so the extraction directory rules above still apply. Ship it next to the executable and use `java.library.path` instead if you would rather not embed it: drop it from the resources and start with `-Djava.library.path=<dir>`.
- **One platform per image.** Only the host platform's library is useful; bundle just that one (the Gradle plugin's default) to keep the executable small.
- **Same release for both halves**, as on the JVM: the metadata matches the JNI lookups of the `vespera_jni` version from the same release. A cdylib from another release may look up something that is not registered, which fails only inside the image (a JNI lookup error, a streaming callback falling back to a slower path, or a `StackOverflowError` from the `jni` crate's recursive lookup).
- **Charsets.** `VesperaResponse.bodyString()` and form decoding honour the `charset` parameter; a native image only contains the charsets GraalVM includes by default, so add `-H:+AddAllCharsets` if your Rust handlers answer in charsets other than UTF-8 / ISO-8859-1 / US-ASCII.
- **Your own app's reflection** (DTOs Jackson binds in Java code, and so on) is outside this metadata; vespera's DTOs live in Rust and need none.
- Tested with GraalVM CE 25 and Spring Boot 4.2, on the servlet stack and on WebFlux (reactor-netty); the metadata uses the classic `*-config.json` format, which GraalVM 22.3 and later read.

## SBOM and provenance

Each release publishes a CycloneDX SBOM next to the JAR on Maven Central
(`kr.devfive:vespera-bridge:<version>:cyclonedx@json`, i.e.
`vespera-bridge-<version>-cyclonedx.json`), and the release workflow attests the
JARs and SBOM with GitHub build provenance. Verify a downloaded JAR with
`gh attestation verify vespera-bridge-<version>.jar --repo dev-five-git/vespera`;
see [SECURITY.md](../../SECURITY.md#verifying-releases) for the SBOM attestation
and the Gradle plugin.

## End-to-end example

See [`examples/rust-jni-demo`](../../examples/rust-jni-demo/) for a complete Rust + Spring Boot integration including build scripts, native bundling, and a curl smoke test. Its `java/demo-reactive-app` module is the WebFlux variant (reactor-netty, no servlet API), whose `ReactiveProxyE2ETest` runs against the real cdylib.

## Breaking changes in 0.8

1. **`VesperaBridgeCoreAutoConfiguration`.** The `VesperaClient` bean, `vespera.bridge.native.*` forwarding, `vespera.bridge.library-name` initialisation and `shutdown-on-close` now come from this new web-agnostic autoconfiguration (non-web applications get them too); bean names and `@ConditionalOnMissingBean` semantics are unchanged. Tests or slices that list `VesperaBridgeAutoConfiguration` / `VesperaBridgeReactiveAutoConfiguration` explicitly (e.g. `@ImportAutoConfiguration`, `AutoConfigurations.of(...)`) must add `VesperaBridgeCoreAutoConfiguration`.
2. **Gradle plugin `bundleNativeLib` is a `Sync`** (was a `Copy`) into its plugin-owned generated resources directory, so a removed target or renamed crate no longer leaves a stale `native/<platform>/` library in the jar. Build scripts that looked the task up as `Copy` should use `Sync` or `AbstractCopyTask`.
3. **Observable:** after `VesperaBridge.shutdown`, `dispatchAsync` (and `VesperaClient.sendAsync` / the WebFlux proxy) completes with `503` instead of `500`; WebFlux streamed responses run on the bounded `VesperaStreamingExecutor` (`vespera.bridge.reactive-streaming.*`, `503` beyond its capacity); springdoc Swagger UI paths are excluded from the proxy automatically; CORS preflights for Java handlers are answered by Spring even with `cors=rust`.

## Breaking changes after 0.5.0

> **Behaviour changes in 0.6 (no code change required, but observable):** the buffered-response cap answers `500` instead of `413` (item 18); CORS preflights are routed to Rust by default (item 19); proxy errors keep filter-set headers and no longer echo exception messages (item 20); the `app` of `DispatchEvent` / the metrics tag is bounded (item 21); a missing native library answers `503` (item 22); a bridge/native release mismatch fails `init` (item 23).

1. **Spring is a provided dependency.** The bridge no longer exports `spring-boot-starter-web` / `jackson-databind`; see [Dependencies](#dependencies--spring-is-provided-by-your-app). Apps that got Spring MVC or Jackson only through the bridge must declare them.
2. **`HEAD` responses advertise the real representation length.** axum answers `HEAD` with an empty body but the `content-length` of the matching `GET`; the proxy now forwards that value (in every dispatch mode) instead of `Content-Length: 0`. For `HEAD`, when Rust declares no length and sends no body, `Content-Length` is left unset rather than `0`; a `GET` whose Rust body is empty keeps `Content-Length: 0`.
3. **Native library extraction location.** The bundled cdylib is extracted to `vespera-native-<sha256-prefix>/` under `vespera.native.dir` / `VESPERA_NATIVE_DIR` / the per-user `<java.io.tmpdir>/vespera-<user.name>` (sanitized to `[A-Za-z0-9._-]`, with a `-<8 hex>` SHA-256 suffix of the raw name when the name had to be changed, was blank, or already ended in `-<8 hex>`) and kept for reuse (only from a verified-private directory on POSIX), instead of a fresh `deleteOnExit` temp file per start; see [Native library loading](#native-library-loading).
4. **Autoconfiguration guard.** `VesperaBridgeAutoConfiguration` is now an `@AutoConfiguration` that also requires Spring MVC (`DispatcherServlet`) and the servlet API on the classpath.
5. **Native defaults now bound resources.** Buffered request bodies are capped at 64 MiB (`413`), buffered responses at 64 MiB in a Spring application (`500`; the Rust-side default is 256 MiB, see item 18), and `dispatchAsync` at 4096 in-flight calls (`503`). Raise or disable them (`0`) via `vespera.bridge.native.*` or the `vespera.limits.*` / `vespera.async.*` system properties. A per-dispatch deadline is available (`dispatch-timeout`, off by default).
6. **`SYNC`/`DIRECT` run on the shared runtime** (see [Synchronous dispatch runtime semantics](#synchronous-dispatch-runtime-semantics-background-tasks)).
7. **`dispatchStreaming` / `dispatchFullStreaming` throw `IOException`** when the response fails after body bytes were written (previously a synthetic 500 header after a partial body), and `dispatchStreaming` now hoists 422 `validation_errors`.
8. **The new `configure*` methods return `boolean`** (`false` + a logged warning when the native side already fixed the value). `configureStreaming(int, int)` keeps its 0.5.x `void` signature for binary compatibility (a not-applied value is logged).
9. **The bridge JAR and the native library must come from the same release.** The `configure*0` JNI hooks now return `boolean`; a new JAR paired with an older native library would bind them to `void` symbols. Rebuild the cdylib against the matching `vespera` crate version whenever you upgrade `vespera-bridge`.
10. **App selection is restrictable and the app header is no longer forwarded.** New `vespera.bridge.exposed-apps`; the `X-Vespera-App` header (or whatever `app-header` names) is stripped before dispatch — Rust handlers no longer see it (each app is its own router, so a handler already knows which app serves it). See [Security](#security-the-app-header-is-client-controlled).
11. **Non-ASCII header values** now cross the wire under the Latin-1 mapping (see [Binary wire format](#binary-wire-format)) instead of being dropped (responses) or double-encoded (requests).
12. **Consumed form-urlencoded bodies are rebuilt** from the request parameters (see [VesperaProxyController behaviour](#vesperaproxycontroller-behaviour)); a resolver's `BIDIRECTIONAL_STREAMING` choice for a form request becomes `STREAMING`.
13. **Request ids are on by default.** Responses carry `X-Request-Id` (an incoming valid id is reused, otherwise a UUID is generated); disable with `vespera.bridge.request-id.enabled=false`. Controllers built by hand with the old constructors have request ids off.
14. **The forwarded path is the application path.** The servlet context path, a prefix servlet mapping and `;` path parameters (e.g. `;jsessionid`) are stripped before dispatch.
15. **Proxy-generated errors are `text/plain`** (the same shape as Rust's `error_wire`) instead of going through Spring's `/error` page; the unknown-app `404` no longer echoes the requested app name.
16. **`ASYNC` responses get no Spring `Range` handling** (see item 24 for the return type).
17. **Gradle plugin `cargoBuild` is a `CargoBuildTask`**, not an `Exec`; build scripts that configure it as `Exec` must be updated.
18. **Buffered-response cap: `500`, enforced natively.** `vespera.bridge.max-buffered-response-bytes` is forwarded to the native cap (Rust stops before buffering the body) and an oversized `SYNC` / `ASYNC` response is answered `500` instead of `413` (413 means *request* too large). The Spring default (64 MiB) now also applies to the native side unless `vespera.bridge.native.max-buffered-response-bytes` / `vespera.limits.maxBufferedResponseBytes` / `VESPERA_MAX_BUFFERED_RESPONSE_BYTES` set it.
19. **CORS preflights reach Rust by default** (`vespera.bridge.cors=rust`); set `vespera.bridge.cors=spring` to keep Spring's preflight handling. Duplicate `Access-Control-*` headers are merged per owner. See [CORS](#cors).
20. **Proxy-written errors** use the fixed body `vespera dispatch failed` for unexpected exceptions (details only in the WARN log) and keep headers set by servlet filters (`resetBuffer()` + dropping only the proxy's own headers, instead of `reset()`).
21. **Bounded app names.** `DispatchEvent.app()` / the `app` metric tag / the WARN log report `UNKNOWN` for client-selected app names not known to be registered (previously the raw header value; an allowlist-rejected app was reported as `_default`).
22. **Missing native library → `503`.** The proxy answers `503` instead of throwing `UnsatisfiedLinkError`; new `VesperaBridge.isShutdown()`; new `vespera` Actuator health indicator.
23. **Version check.** `VesperaBridge.init` fails when the native library's `major.minor` differs from the bridge's (`-Dvespera.native.versionCheck=warn|off` to relax).
24. **ASYNC** returns a `DeferredResult` (was a `CompletableFuture`) from `proxy(...)`, records a Spring async timeout once as `503`, and serves the body as a zero-copy `InputStreamResource` view of the wire response (no `Range` handling, same as before).

## 0.2.0 breaking changes

### 1. Autoconfigured default `DispatchModeResolver` flipped to `SmartDispatchModeResolver`

Pre-0.2.0 the autoconfigured default was [`BidirectionalStreamingDispatchModeResolver`](src/main/java/com/devfive/vespera/bridge/BidirectionalStreamingDispatchModeResolver.java) — every request that may carry a body streamed both ways, ~24.1 µs per round-trip uniform. Since 0.2.0 the default is [`SmartDispatchModeResolver`](src/main/java/com/devfive/vespera/bridge/SmartDispatchModeResolver.java) — small bounded safe requests take `DIRECT` (~2.2 µs), small unsafe requests take `SYNC` (~3.2 µs; `DIRECT` since 0.10.0), everything else still streams (~24.1 µs).

| Request shape | Pre-0.2.0 mode | 0.2.0+ mode |
|---|---|---|
| Small/bodyless safe (GET/HEAD/OPTIONS, ≤ 1 MiB CL or provably bodyless) | `STREAMING` / `BIDIRECTIONAL_STREAMING` | `DIRECT` |
| Small unsafe (POST/PUT/PATCH/DELETE, ≤ 256 KiB CL) | `BIDIRECTIONAL_STREAMING` | `SYNC` (`DIRECT` since 0.10.0) |
| Large or unknown-length body | `BIDIRECTIONAL_STREAMING` | `BIDIRECTIONAL_STREAMING` |

Trade-offs the new default makes:
- **DIRECT** writes the wire response straight into a pooled per-thread direct `ByteBuffer` (16 KiB response / 8 KiB request → `vespera.direct.maxBufferBytes`, default 4 MiB).  Responses larger than the pooled buffer trigger a single retry with a bigger buffer, which **re-runs the Rust handler** — which is why DIRECT is gated on safe methods only.  (Since the native overflow stash, an overflow is fetched into a grown buffer or streamed from the stash instead; the handler runs once.)
- **SYNC** fully buffers the response on the JVM heap.  The 256 KiB request-size gate keeps the response size reasonable for JSON-RPC-shaped traffic; large or unknown-length bodies still stream.

**Opt out** (restore the pre-0.2.0 default):

```yaml
vespera:
  bridge:
    dispatch-mode: bidirectional-streaming
```

Or register a custom [`DispatchModeResolver`](src/main/java/com/devfive/vespera/bridge/DispatchModeResolver.java) bean — `@ConditionalOnMissingBean` ensures it wins over both the property and the autoconfigured default.

### 2. `DecodedResponse.body()` returns `ByteBuffer`

`DecodedResponse.body()` now returns a read-only `java.nio.ByteBuffer` (zero-copy view over the wire bytes); the owned `byte[]` materialisation moved to `DecodedResponse.bodyBytes()`.  Callers that previously consumed `body()` as `byte[]` must switch to `bodyBytes()` (or read directly from the buffer).

## Migrating from the JSON-envelope bridge (≤ 0.0.13)

The pre-0.0.14 bridge used `dispatch(String) → String` with base64-encoded binary bodies. Migration:

| Before | After |
|---|---|
| `VesperaBridge.dispatch(json)` | `encodeRequest(...)` → `dispatchBytes(...)` → `decodeResponse(...)` |
| `body_bytes_b64` field on the response JSON | raw body bytes after the wire header (no base64) |
| ~33 % size overhead on binary bodies | zero overhead |

Existing users of `VesperaProxyController` need no code change — the controller was rewritten to the new wire path internally. Direct callers of `VesperaBridge.dispatch(String)` must update; the old method was removed in 0.0.14.
