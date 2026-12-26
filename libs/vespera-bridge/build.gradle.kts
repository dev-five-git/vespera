import java.util.zip.ZipFile
import org.jetbrains.kotlin.gradle.dsl.KotlinVersion

plugins {
    `java-library`
    // Kotlin extensions (src/main/kotlin, `VesperaKotlin.kt`) ship INSIDE this
    // JAR — no separate artifact. kotlin-stdlib / kotlinx-coroutines are
    // compileOnly (gradle.properties: kotlin.stdlib.default.dependency=false),
    // so the POM stays empty and Java users never load a Kotlin class.
    kotlin("jvm") version "2.4.21"
    jacoco
    id("com.vanniktech.maven.publish") version "0.37.0"
    // CycloneDX SBOM of the published JAR (see "SBOM" at the end of this file).
    id("org.cyclonedx.bom") version "3.6.1"
}

group = "kr.devfive"
version = "0.11.1"

java {
    toolchain {
        languageVersion.set(JavaLanguageVersion.of(17))
    }
    withSourcesJar()
}

kotlin {
    jvmToolchain(17)
    explicitApi()
    compilerOptions {
        // Oldest language/API level the compiler still accepts, so Kotlin
        // consumers on older compilers (Spring Boot 3.5 ships Kotlin 1.9)
        // can read the extension metadata (a compiler reads metadata up to one
        // version ahead). 2.0 is deprecated as a language version: silence that.
        languageVersion.set(KotlinVersion.KOTLIN_2_0)
        apiVersion.set(KotlinVersion.KOTLIN_2_0)
        freeCompilerArgs.add("-Xsuppress-version-warnings")
    }
}

tasks.withType<Javadoc>().configureEach {
    options.encoding = "UTF-8"
    (options as StandardJavadocDocletOptions).addStringOption("Xdoclint:none", "-quiet")
}

tasks.withType<JavaCompile>().configureEach {
    options.encoding = "UTF-8"
}

// The configuration processor merges additional-spring-configuration-metadata.json
// from the processed resources, so they must exist before compileJava runs.
tasks.named<JavaCompile>("compileJava") {
    inputs.files(tasks.named("processResources"))
}

// Embed the bridge version for VesperaVersions (bridge <-> native release check).
val bridgeVersion = project.version.toString()
tasks.named<ProcessResources>("processResources") {
    inputs.property("bridgeVersion", bridgeVersion)
    filesMatching("**/vespera-bridge.properties") {
        expand("version" to bridgeVersion)
    }
}

repositories {
    mavenCentral()
}

// ── Dependency model (BREAKING after 0.5.0 — see README "Dependencies") ──
//
// Spring is PROVIDED by the consuming application, not dragged in by the
// bridge: everything Spring/servlet/slf4j is `compileOnly`, so the published
// POM lists NO Spring dependencies.  Every Spring Boot app already has
// spring-boot-autoconfigure + spring-webmvc + a servlet API + slf4j on its
// classpath via spring-boot-starter-web(mvc); a non-Spring consumer (plain
// VesperaBridge / codec usage) gets a JAR with zero transitive dependencies.
// The Spring-typed classes (proxy controller, autoconfiguration, resolvers)
// are only loaded through the Spring Boot autoconfiguration, which is
// @ConditionalOnClass-guarded.
//
// Compile target: Spring Boot 4.2 / Spring Framework 7.1.  Runtime support
// for Spring Boot 3.5 / Framework 6.2 is verified by the `testBoot3` task.
val springBootVersion = "4.2.1"
val springFrameworkVersion = "7.1.1"
val springBoot3Version = "3.5.16"
val springFramework3Version = "6.2.19"
// What Spring Boot `springBootVersion` brings; `testBoot3` runs on reactor-netty 1.2.
val reactorNettyVersion = "1.4.1"
val tomcatVersion = "11.0.30"
// What each of the three Spring Boot versions brings.
val springSecurityVersion = "7.2.1"
val springSecurity3Version = "6.5.11"
val oldestSpringSecurity3Version = "6.5.0"
// The first release of the 3.5 line, its Framework and a springdoc of its time, for
// `testBoot3Oldest`.
val oldestSpringBoot3Version = "3.5.0"
val oldestSpringFramework3Version = "6.2.7"
val oldestSpringdoc3Version = "2.8.9"
val micrometerVersion = "1.18.1"
// Optional springdoc-openapi integration (VesperaSpringdocAutoConfiguration):
// springdoc 3.x targets Boot 4, 2.x Boot 3.5 — the APIs the bridge uses exist in both.
// springdoc <= 3.2.0 (and 2.x) bring swagger-core 2.2.x on Jackson 2; springdoc 3.2.1+
// brings swagger-core 3 on Jackson 3 (`Json31.mapper()` returns tools.jackson's
// ObjectMapper). VesperaOpenApiMerger links against neither Jackson (OpenApiJson +
// SwaggerJson31), and all three lines are tested:
//   `test`              springdocVersion             (Boot 4, swagger-core 2.2.x)
//   `testSwaggerCore3`  springdocSwaggerCore3Version (Boot 4, swagger-core 3, no Jackson 2)
//   `testBoot3`         springdoc3Version            (Boot 3.5, swagger-core 2.2.x)
// Keep springdocVersion on the last swagger-core-2.2.x release (3.2.0) while that
// line is supported: bumping it to 3.2.1+ leaves only `testBoot3` on swagger-core 2.2.x.
val springdocVersion = "3.2.0"
val springdocSwaggerCore3Version = "3.3.1"
val springdoc3Version = "2.10.2"
// Kotlin extensions: compiled against these, provided by the Kotlin app.
// kotlinx-coroutines >= 1.7 carries `kotlinx.coroutines.future.await` in core.
// Stay on 2.4 with the compiler plugin above: Kotlin 2.5 refuses the language levels 2.0 and 2.1,
// and an app on Kotlin 1.9 (Spring Boot 3.5) reads the metadata of 2.0 at most.
val kotlinVersion = "2.4.21"
val coroutinesVersion = "1.11.0"

dependencies {
    // Optional Kotlin extensions (VesperaKotlin.kt) — provided by the Kotlin app;
    // only `sendAwait` needs kotlinx-coroutines-core at runtime.
    compileOnly("org.jetbrains.kotlin:kotlin-stdlib:$kotlinVersion")
    compileOnly("org.jetbrains.kotlinx:kotlinx-coroutines-core:$coroutinesVersion")
    // JSpecify nullability on the client API (VesperaClient / VesperaRequest /
    // VesperaResponse / VesperaClientException): Kotlin reads them from the
    // class files, so callers get `String?` / `String` instead of platform
    // types. Annotations are not needed at runtime.
    compileOnly("org.jspecify:jspecify:1.0.1")

    compileOnly("org.springframework.boot:spring-boot-autoconfigure:$springBootVersion")
    compileOnly("org.springframework:spring-webmvc:$springFrameworkVersion")
    compileOnly("jakarta.servlet:jakarta.servlet-api:6.1.0")
    // Optional: the WebFlux proxy (VesperaBridgeReactiveAutoConfiguration and
    // the Reactive* / VesperaReactive* classes) only loads in a REACTIVE web
    // application, whose spring-webflux + reactor-core come with the app
    // (spring-boot-starter-webflux). compileOnly keeps both out of the POM.
    compileOnly("org.springframework:spring-webflux:$springFrameworkVersion")
    // Optional like the server itself: ReactorNettyRequest.Netty is the only class
    // linked against it (and Netty), and is left alone where WebFlux runs on another.
    compileOnly("io.projectreactor.netty:reactor-netty-http:$reactorNettyVersion")
    // Optional: ServletWebSockets.Bridge is linked against the WebSocket API and Tomcat's session,
    // which come with the Tomcat starter (this artifact has both), and used where the server has the API.
    compileOnly("org.apache.tomcat.embed:tomcat-embed-websocket:$tomcatVersion")
    // Optional: SecurityAuthorities.Security, the only class linked against it, reads the
    // authorities of the forwarded principal where the application has Spring Security.
    compileOnly("org.springframework.security:spring-security-core:$springSecurityVersion")
    compileOnly("org.slf4j:slf4j-api:2.0.20")
    // Optional: MicrometerDispatchObserver / VesperaBridgeMetricsAutoConfiguration
    // only load when the application ships Micrometer (e.g. via Actuator).
    compileOnly("io.micrometer:micrometer-core:$micrometerVersion")
    // Optional: VesperaSpringdocAutoConfiguration only loads when the application
    // ships springdoc-openapi (webmvc-api or -ui); its swagger-core types come
    // with it. No bridge class references a Jackson type (see springdocVersion).
    compileOnly("org.springdoc:springdoc-openapi-starter-webmvc-ui:$springdocVersion")
    // Optional: the `vespera` Actuator health indicator. Boot 4 moved the health
    // API to spring-boot-health (org.springframework.boot.health.contributor);
    // Boot 3.5 keeps it in spring-boot-actuator (org.springframework.boot.actuate
    // .health). Both are compiled against (non-transitively, so the Boot 3 jar
    // does not drag Boot 3 core onto the compile classpath) and each indicator
    // is only loaded behind a class-name guard.
    compileOnly("org.springframework.boot:spring-boot-health:$springBootVersion")
    compileOnly("org.springframework.boot:spring-boot-actuator:$springBoot3Version") {
        isTransitive = false
    }

    // IDE metadata for `vespera.bridge.*`: generates
    // META-INF/spring-configuration-metadata.json (field Javadoc becomes the
    // description) and merges src/main/resources/META-INF/
    // additional-spring-configuration-metadata.json (value hints, properties
    // read only through @ConditionalOnProperty). Compile-time only — the
    // generated JSON is a plain resource, valid for Boot 3.5 and 4 alike.
    annotationProcessor("org.springframework.boot:spring-boot-configuration-processor:$springBootVersion")

    testImplementation("org.springframework.boot:spring-boot-starter-web:$springBootVersion")
    // WebFlux proxy tests: WebTestClient + a real reactor-netty server.
    testImplementation("org.springframework.boot:spring-boot-starter-webflux:$springBootVersion")
    testImplementation("org.springframework.security:spring-security-core:$springSecurityVersion")
    testImplementation("io.micrometer:micrometer-core:$micrometerVersion")
    testRuntimeOnly("io.micrometer:context-propagation:1.2.1")
    testImplementation("org.springdoc:springdoc-openapi-starter-webmvc-ui:$springdocVersion")
    testImplementation("org.springframework.boot:spring-boot-health:$springBootVersion")
    // VesperaWireTest cross-checks the hand-rolled JSON codec against Jackson.
    testImplementation("com.fasterxml.jackson.core:jackson-databind:2.23.1")
    testImplementation("org.junit.jupiter:junit-jupiter:6.1.3")
    testImplementation("org.jetbrains.kotlin:kotlin-stdlib:$kotlinVersion")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:$coroutinesVersion")
    // MockHttpServletRequest for resolver unit tests (no servlet container).
    testImplementation("org.springframework:spring-test:$springFrameworkVersion")
    // WebApplicationContextRunner for autoconfigure branch tests
    // (its AssertableWebApplicationContext implements AssertJ's
    // AssertProvider, so assertj-core must be on the test classpath).
    testImplementation("org.springframework.boot:spring-boot-test:$springBootVersion")
    testImplementation("org.assertj:assertj-core:3.27.7")
    testRuntimeOnly("org.junit.platform:junit-platform-launcher:6.1.3")
}

// ── Spring Boot 3.5 compatibility run ──────────────────────────────────
// Runs the SAME compiled main + test classes (built against Boot 4 /
// Framework 7) on a Spring Boot 3.5 / Framework 6.2 runtime classpath, so any
// Boot-4-only API the bridge links against fails here as NoSuchMethodError /
// NoClassDefFoundError instead of in a user's Boot 3 app.  The test sources
// must therefore stick to Spring TEST APIs present in both lines (e.g.
// `HttpHeaders.getFirst`, not the Framework-7-only `containsHeader`).
val testBoot3Runtime: Configuration = configurations.create("testBoot3Runtime") {
    isCanBeConsumed = false
    isCanBeResolved = true
}

dependencies {
    testBoot3Runtime("org.springframework.boot:spring-boot-starter-web:$springBoot3Version")
    testBoot3Runtime("org.springframework.boot:spring-boot-starter-webflux:$springBoot3Version")
    testBoot3Runtime("org.springframework.security:spring-security-core:$springSecurity3Version")
    testBoot3Runtime("io.micrometer:micrometer-core:$micrometerVersion")
    testBoot3Runtime("io.micrometer:context-propagation:1.1.4")
    testBoot3Runtime("org.springdoc:springdoc-openapi-starter-webmvc-ui:$springdoc3Version")
    testBoot3Runtime("org.springframework.boot:spring-boot-actuator:$springBoot3Version")
    testBoot3Runtime("org.springframework.boot:spring-boot-test:$springBoot3Version")
    testBoot3Runtime("org.springframework:spring-test:$springFramework3Version")
    testBoot3Runtime("com.fasterxml.jackson.core:jackson-databind:2.23.1")
    testBoot3Runtime("org.junit.jupiter:junit-jupiter:6.1.3")
    testBoot3Runtime("org.jetbrains.kotlin:kotlin-stdlib:$kotlinVersion")
    testBoot3Runtime("org.jetbrains.kotlinx:kotlinx-coroutines-core:$coroutinesVersion")
    testBoot3Runtime("org.assertj:assertj-core:3.27.7")
    testBoot3Runtime("org.junit.platform:junit-platform-launcher:6.1.3")
}

val testBoot3 = tasks.register<Test>("testBoot3") {
    description = "Runs the unit suite against a Spring Boot $springBoot3Version runtime."
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    useJUnitPlatform()
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["main"].output + sourceSets["test"].output + testBoot3Runtime
    shouldRunAfter(tasks.named("test"))
}

// The same once more on the first release of that line. A method that only a later
// patch of Spring, Reactor or reactor-netty has is there in `testBoot3` and missing
// for a user who stayed on it (Boot 3.5.0 to 3.5.6 bring reactor-core < 3.7.12). Not
// a part of `test`: one CI job runs it.
val testBoot3OldestRuntime: Configuration = configurations.create("testBoot3OldestRuntime") {
    isCanBeConsumed = false
    isCanBeResolved = true
    extendsFrom(testBoot3Runtime)
    resolutionStrategy.eachDependency {
        when (requested.group) {
            "org.springframework.boot" -> useVersion(oldestSpringBoot3Version)
            "org.springframework" -> useVersion(oldestSpringFramework3Version)
            "org.springframework.security" -> useVersion(oldestSpringSecurity3Version)
            "org.springdoc" -> useVersion(oldestSpringdoc3Version)
        }
    }
}

tasks.register<Test>("testBoot3Oldest") {
    description = "Runs the unit suite against a Spring Boot $oldestSpringBoot3Version runtime."
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    useJUnitPlatform()
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["main"].output + sourceSets["test"].output + testBoot3OldestRuntime
}

// Run it whenever the unit suite runs (CI invokes `./gradlew test`), so a
// Boot-4-only API reference fails the build rather than a Boot 3 user.
tasks.named("test") {
    finalizedBy(testBoot3)
}

tasks.named("check") {
    dependsOn(testBoot3)
}

// ── swagger-core 3 run (springdoc 3.2.1+) ─────────────────────────────────
// The SAME compiled main + test classes on a Boot 4 runtime with springdoc
// $springdocSwaggerCore3Version, whose swagger-core 3 is built on Jackson 3. Jackson 2
// databind is excluded, so any bridge code still linked to Jackson 2 (or to
// swagger-core 2.2.x's Jackson-2 signatures, like the pre-fix
// `Json31.mapper()` call) fails here. Only the springdoc tests run: the rest of the
// unit suite uses Jackson 2 as a test helper and does not touch springdoc.
val testSwaggerCore3Runtime: Configuration = configurations.create("testSwaggerCore3Runtime") {
    isCanBeConsumed = false
    isCanBeResolved = true
    exclude(group = "com.fasterxml.jackson.core", module = "jackson-databind")
}

dependencies {
    testSwaggerCore3Runtime("org.springframework.boot:spring-boot-starter-web:$springBootVersion")
    testSwaggerCore3Runtime("org.springdoc:springdoc-openapi-starter-webmvc-ui:$springdocSwaggerCore3Version")
    testSwaggerCore3Runtime("org.springframework.boot:spring-boot-test:$springBootVersion")
    testSwaggerCore3Runtime("org.springframework:spring-test:$springFrameworkVersion")
    testSwaggerCore3Runtime("org.junit.jupiter:junit-jupiter:6.1.3")
    testSwaggerCore3Runtime("org.assertj:assertj-core:3.27.7")
    testSwaggerCore3Runtime("org.junit.platform:junit-platform-launcher:6.1.3")
}

val testSwaggerCore3 = tasks.register<Test>("testSwaggerCore3") {
    description = "Runs the springdoc tests against springdoc $springdocSwaggerCore3Version (swagger-core 3, Jackson 3)."
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    useJUnitPlatform()
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["main"].output + sourceSets["test"].output + testSwaggerCore3Runtime
    // Class-file patterns (not a JUnit filter): the other test classes are never
    // even loaded, as some of them link Jackson 2 test helpers.
    include(
        "**/OpenApiJsonTest*.class",
        "**/VesperaOpenApiMergerTest*.class",
        "**/VesperaSpringdoc*Test*.class",
        "**/VesperaOpenApiDocsMappingTest*.class",
        "**/InProcessOpenApiSourceTest*.class",
        "**/SpringdocUiPathsTest*.class",
        "**/SwaggerCoreLineTest*.class",
    )
    systemProperty("vespera.test.swaggerCoreMajor", "3")
    shouldRunAfter(tasks.named("test"))
}

tasks.named("test") {
    finalizedBy(testSwaggerCore3)
}

tasks.named("check") {
    dependsOn(testSwaggerCore3)
}

// The allocation-budget tests (AllocationBudget) print what they measured with
// `-Dvespera.allocBudget.print=true` (run with `-i` to see the lines), on every
// test leg: the budgets must hold on both Spring lines.
tasks.withType<Test>().configureEach {
    System.getProperty("vespera.allocBudget.print")?.let { systemProperty("vespera.allocBudget.print", it) }
}

tasks.named<Test>("test") {
    useJUnitPlatform()
    // Opt-in micro-benchmarks (PerfAllocBench, gated by @EnabledIfSystemProperty)
    // read this property; propagate it from the Gradle CLI into the forked test
    // JVM — same pattern as the rust-jni-demo demo-app.
    System.getProperty("vespera.bench")?.let { systemProperty("vespera.bench", it) }
    finalizedBy(tasks.named("jacocoTestReport"))
}

// The JNI wrappers and the Spring proxy only execute with a real cdylib loaded,
// which this module's unit tests cannot do. That code IS exercised — by the
// demo-app E2E suite in examples/rust-jni-demo/java, a SEPARATE Gradle build.
// Merging its execution data (when present) makes the report describe what
// actually ran rather than only what the unit suite can reach; the class IDs
// match because demo-app resolves this exact build's JAR from mavenLocal.
val demoAppExecutionData = rootProject.layout.projectDirectory
    .file("../../examples/rust-jni-demo/java/demo-app/build/jacoco/test.exec")
// demo-app's `isolated-jvm` tests (library-name auto-init, the buffered-response
// cap, ...) run in its `isolatedJvmTest` task, which writes its own file.
val demoAppIsolatedExecutionData = rootProject.layout.projectDirectory
    .file("../../examples/rust-jni-demo/java/demo-app/build/jacoco/isolatedJvmTest.exec")
// The WebFlux E2E app (demo-reactive-app) drives VesperaReactiveProxyHandler
// through the same real cdylib.
val demoReactiveAppExecutionData = rootProject.layout.projectDirectory
    .file("../../examples/rust-jni-demo/java/demo-reactive-app/build/jacoco/test.exec")

tasks.named<JacocoReport>("jacocoTestReport") {
    dependsOn(tasks.named("test"))
    executionData.setFrom(
        files(
            layout.buildDirectory.file("jacoco/test.exec"),
            demoAppExecutionData,
            demoAppIsolatedExecutionData,
            demoReactiveAppExecutionData,
        ).filter { it.exists() },
    )
    reports {
        xml.required.set(true)
        html.required.set(true)
    }
}

// Gate Maven Central signing on the presence of in-memory signing
// credentials so `publishToMavenLocal` works for development /
// dogfooding without GPG keys, while production releases still sign.
//
// We probe `signingInMemoryKey` (the actual PGP private key) rather
// than `signingInMemoryKeyId` because CI only sets the former — the
// vanniktech maven-publish plugin's `signAllPublications()` derives
// the key ID from the key bytes when no explicit ID is supplied.
val shouldSign = !providers.gradleProperty("signingInMemoryKey").orNull.isNullOrBlank()
        || !System.getenv("ORG_GRADLE_PROJECT_signingInMemoryKey").isNullOrBlank()

mavenPublishing {
    publishToMavenCentral(automaticRelease = true)
    if (shouldSign) signAllPublications()

    coordinates(
        groupId = "kr.devfive",
        artifactId = "vespera-bridge",
        version = project.version.toString(),
    )

    pom {
        name.set("vespera-bridge")
        description.set("JNI bridge for Rust vespera engine - drop-in Spring proxy with single-JAR deployment")
        url.set("https://github.com/dev-five-git/vespera")

        licenses {
            license {
                name.set("Apache License, Version 2.0")
                url.set("https://www.apache.org/licenses/LICENSE-2.0")
            }
        }

        developers {
            developer {
                id.set("owjs3901")
                name.set("devfive")
                email.set("contact@devfive.kr")
            }
        }

        scm {
            url.set("https://github.com/dev-five-git/vespera")
            connection.set("scm:git:git://github.com/dev-five-git/vespera.git")
            developerConnection.set("scm:git:ssh://git@github.com:dev-five-git/vespera.git")
        }
    }
}

// ── SBOM ──────────────────────────────────────────────────────────────────
// CycloneDX SBOM of exactly what this JAR ships to consumers: the
// runtimeClasspath (empty today — every Spring/servlet/slf4j/Micrometer
// dependency is compileOnly, see "Dependency model" above). Published next to
// the JAR as `vespera-bridge-<version>-cyclonedx.json` (classifier
// `cyclonedx`, the convention of the CycloneDX Maven/Gradle tooling), signed
// with the rest of the publication for Maven Central. CI (`sbom` job) builds it
// on every PR; the release job additionally attests it against the JAR.
val cyclonedxDirectBom = tasks.named<org.cyclonedx.gradle.CyclonedxDirectTask>("cyclonedxDirectBom") {
    includeConfigs = listOf("runtimeClasspath")
    xmlOutput.unsetConvention()
    jsonOutput.set(
        layout.buildDirectory.file("reports/cyclonedx-direct/${project.name}-${project.version}-cyclonedx.json"),
    )
}

publishing {
    publications.withType<MavenPublication>().configureEach {
        artifact(cyclonedxDirectBom.flatMap { it.jsonOutput }) {
            classifier = "cyclonedx"
            extension = "json"
            builtBy(cyclonedxDirectBom)
        }
    }
}

// ── Published dependency check ────────────────────────────────────────────
// Spring, the servlet API, Spring WebFlux / Reactor, Micrometer and springdoc
// are all compileOnly: the published POM (and Gradle module metadata) must
// declare NO dependencies, so a
// consumer without WebFlux (or without Spring at all) never receives it
// transitively. Runs with the unit suite (CI invokes `./gradlew test`).
val verifyPublishedPom = tasks.register("verifyPublishedPom") {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Fails when the published POM or Gradle module metadata declares any dependency."
    dependsOn(tasks.withType<GenerateMavenPom>(), tasks.withType<GenerateModuleMetadata>())
    val pomFile = layout.buildDirectory.file("publications/maven/pom-default.xml")
    val moduleFile = layout.buildDirectory.file("publications/maven/module.json")
    inputs.files(pomFile, moduleFile)
    doLast {
        val module = moduleFile.get().asFile.readText()
        if (module.contains("\"dependencies\"")) {
            throw GradleException("The published Gradle module metadata must not declare dependencies:\n$module")
        }
        val pom = pomFile.get().asFile.readText()
        // Same license as the repository LICENSE and the Rust crates (Apache-2.0).
        if (!pom.contains("<name>Apache License, Version 2.0</name>") ||
            !pom.contains("<url>https://www.apache.org/licenses/LICENSE-2.0</url>") ||
            pom.contains("opensource.org/licenses/MIT")
        ) {
            throw GradleException("The published POM must declare the Apache-2.0 license (only):\n$pom")
        }
        if (pom.contains("<dependencies>") || pom.contains("<dependency>")) {
            throw GradleException(
                "The published POM must not declare dependencies (Spring / servlet / WebFlux / " +
                    "Reactor / Micrometer are compileOnly):\n$pom",
            )
        }
    }
}

tasks.named("check") {
    dependsOn(verifyPublishedPom)
}

tasks.named("test") {
    finalizedBy(verifyPublishedPom)
}

// ── License in every JAR ──────────────────────────────────────────────────
// The repository LICENSE (Apache-2.0, as declared in the POM) ships as
// META-INF/LICENSE of the main, sources and javadoc JARs.
val repositoryLicense = layout.projectDirectory.file("../../LICENSE")
// AbstractArchiveTask, not Jar: vanniktech's `plainJavadocJar` is no Jar subtype.
val publishedJars = tasks.withType<AbstractArchiveTask>().matching {
    it.name in setOf("jar", "sourcesJar", "javadocJar", "plainJavadocJar")
}
publishedJars.configureEach {
    from(repositoryLicense) {
        into("META-INF")
    }
}

val verifyJarLicenses = tasks.register("verifyJarLicenses") {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Fails when a published JAR lacks the repository LICENSE as META-INF/LICENSE."
    val jars = publishedJars
    dependsOn(jars)
    val jarFiles = files(jars) // lazy: the javadoc JAR task is registered later
    val license = repositoryLicense.asFile
    inputs.files(jarFiles)
    doLast {
        val expected = license.readText()
        if (!expected.contains("Apache License") || !expected.contains("Version 2.0")) {
            throw GradleException("$license is not the Apache-2.0 license the POM declares")
        }
        if (jarFiles.files.size < 3) {
            throw GradleException("expected the main, sources and javadoc JARs, got ${jarFiles.files}")
        }
        jarFiles.files.forEach { jar ->
            ZipFile(jar).use { zip ->
                val entry = zip.getEntry("META-INF/LICENSE")
                    ?: throw GradleException("$jar has no META-INF/LICENSE")
                val packaged = zip.getInputStream(entry).use { it.readBytes().toString(Charsets.UTF_8) }
                if (packaged != expected) {
                    throw GradleException("$jar META-INF/LICENSE differs from the repository LICENSE")
                }
            }
        }
    }
}

tasks.named("check") {
    dependsOn(verifyJarLicenses)
}

tasks.named("test") {
    finalizedBy(verifyJarLicenses)
}
