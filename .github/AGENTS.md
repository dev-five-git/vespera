# CI KNOWLEDGE BASE

> Moved from the root `AGENTS.md`. What each job in `.github/workflows/` runs and gates.

```bash
# CI: jni-e2e job (JDK 17 on ubuntu/windows/macos + ubuntu-24.04-arm +
# macos-15-intel; JDK 21/25 on ubuntu; Microsoft's build on the two ARM hosts,
# which hold no Temurin 17 and would wait for Adoptium's API) runs the vespera-bridge
# unit suite AND the demo-app E2E tests (incl. StreamingClosureStressTest and
# StreamingBufferGcStressTest: a child JVM under -Xmx64m -Xcheck:jni streaming
# through the weakly held >64 KiB arrays under System.gc() pressure, with the
# JNI global / weak reference balance read from -Xlog:oopstorage+ref);
# the JDK 17 legs also run the vespera-bridge-gradle-plugin test suite, and
# ubuntu's the bridge suite on Spring Boot 3.5.0 (`testBoot3Oldest`).
# It is also the coverage for `crates/vespera_jni`, which tarpaulin excludes
# (`#![cfg(not(tarpaulin_include))]`) because its symbols need a live JVM.
# See .github/workflows/CI.yml

# Other CI gates (.github/workflows/CI.yml). The main-only changepacks release
# job, the only job that receives publish secrets, waits for exactly its `needs:`
# list: lint, msrv, deny, sbom, test, test-os, test-alpine, cache-differential,
# jni-e2e, jni-e2e-musl, miri, loom, features.
# The gates below that are not in that list are not release gates (see each
# entry: semver is PR-only; minimal-versions, fuzz-build and native-image are
# not gates; rust-branch-coverage is observational):
#   lint     cargo fmt --all --check + both clippy feature sets (= `prelint`:
#            `--all-targets --all-features`, then one no-default-features run
#            per package (`-p vespera`, `-p vespera_core`, `-p vespera_macro`,
#            `-p vespera_inprocess`, `-p vespera_jni`, five separate
#            invocations: a single multi-`-p` run unifies features across the
#            packages, so vespera_inprocess would be linted with vespera_jni's
#            connect-info + runtime on), never `--workspace`, whose feature
#            unification hides defaults-off builds),
#            cargo doc, doctests (the coverage run compiles none),
#            bun install --frozen-lockfile, oxlint, bun test
#   msrv     cargo check --all-features on Rust 1.88 (`rust-version` in the root
#            Cargo.toml) for the 5 published crates — examples need newer Rust
#   deny     cargo deny check (deny.toml: advisories, licenses, bans, sources)
#   sbom     what only the release job would find out: `cargo publish --dry-run`,
#            then scripts/sbom.sh: CycloneDX SBOMs of all 7 packages (5 crates via a
#            hash-pinned cargo-cyclonedx; both Java libs via org.cyclonedx.bom
#            `cyclonedxDirectBom`), uploaded as the `sbom` workflow artifact
#   test-os  cargo test --workspace on windows-latest + macos-latest
#   test-alpine vespera_macro unit tests + axum-example in `rust:alpine` (a musl
#            build host: `std::env::args_os()` is empty inside a proc macro there,
#            see `env_access::process_args`) and its openapi.json unchanged
#   jni-e2e-musl the rust-jni-demo cdylib (default features, dynamic musl, no
#            LTO) on a musl JVM in the same image: ctypes_demo.py and
#            `:demo-app:test`. A musl loader refuses what a glibc one accepts:
#            every cdylib with mimalloc in it failed to load there until it was
#            built for the local-dynamic TLS model (mimalloc 3.7.3+ does so itself)
#   cache-differential scripts/expand-diff.sh over the two
#            example crates: cold, warm, mtime-reset and touched-file expansions
#            must give the same tokens and the same openapi.json (hit == miss),
#            and a planted stale route cache must NOT (its negative control: a
#            comparison that cannot fail proves nothing). A release gate since
#            the control exists: it builds two crates and compares files, no
#            timing and no network beyond the dependency fetch every job makes
#   semver   (PRs only, not a release gate) cargo-semver-checks per published
#            crate; release type is read from .changepacks/changepack_log_*.json,
#            so an intentional break must be declared as a Minor (0.x) / Major bump
#   miri     cargo miri nextest run (pinned nightly) over every vespera_inprocess
#            unit test + the JNI-free unsafe helpers of vespera_jni, split over
#            two runners (`--partition`: matrix and divisor must agree);
#            `#[cfg_attr(miri, ignore = "...")]` only for child-process or
#            pathologically slow tests (`.config/nextest.toml` default-miri)
#   loom     RUSTFLAGS="--cfg vespera_loom" cargo test --release --lib loom_
#            (LOOM_MAX_PREEMPTIONS=3) `-p vespera_inprocess --features
#            runtime`: runtime lease gate vs shutdown drain
#            (`runtime/gate.rs`) and the async in-flight cap shared by JNI and
#            the C ABI (`runtime/in_flight.rs`), the host-thread `Parker` (`park.rs`), the
#            cancellation registry (`cancel.rs`) and the
#            producer finish protocol on the real `BidiShared` (`streaming/shared.rs`). Custom cfg, NOT
#            `cfg(loom)` — that flips tokio into its own loom build
#   features per-package feature isolation (`-p`, never `--workspace`: the
#            examples' features unify into workspace builds): `cargo hack
#            check --each-feature --no-dev-deps` for vespera + vespera_inprocess
#            (RUSTFLAGS=-D warnings), `cargo test -p vespera
#            --no-default-features`, trybuild under `--features cron` /
#            `cron-tz` + `--no-default-features --features cron --lib cron`,
#            `--no-default-features --features mcp` (its unit tests without
#            axum's `matched-path` / `original-uri`, and its UI case),
#            `cargo test -p vespera_inprocess --no-default-features` and
#            `--no-default-features --features ffi` — the only place the
#            feature-OFF UI cases (`cron_tz_needs_feature`,
#            `multipart_needs_feature`, `route_mcp_needs_feature`) and
#            `time_zone_without_feature` run
#   bench           (bench.yml, PRs touching crates/**, Cargo.toml/.lock)
#                   criterion gate on the
#                   in-process hot path (+ streaming_path): merge base vs
#                   head, 5 interleaved paired rounds, FAIL iff median > +10%
#                   AND every round > +5% (scripts/bench-interleaved.sh; also
#                   fails when no bench could be compared — a gate that
#                   measured nothing; not timed at all when objcopy finds
#                   byte-identical code and data sections on both sides, e.g.
#                   a vespera_macro-only PR: both builds share one
#                   --remap-path-prefix set and one SOURCE_DATE_EPOCH, since C
#                   __TIME__ strings made every Linux pair differ)
#   jni-bench-gate  (jni-bench-gate.yml, PRs touching crates/vespera* /
#                   libs/vespera-bridge / rust-jni-demo's Rust side /
#                   Cargo.toml/.lock / its scripts) the same rule over real
#                   JNI dispatch: rust-jni-demo cdylib (pinned alignment
#                   RUSTFLAGS) + bridge JAR per side, one fresh JVM per side per
#                   round running libs/vespera-bridge/bench/JniDispatchBench.java
#                   (sync / direct / streaming GET, 64 KiB full-streaming POST,
#                   async GET, VesperaClient 16 KiB text echo); logic in
#                   scripts/jni-bench-interleaved.sh +
#                   scripts/jni-bench-compare.ts (unit-tested by `bun test`).
#                   Local: CARGO_JOBS=2 scripts/jni-bench-interleaved.sh origin/main
#                   jni-bench.yml stays nightly + informational (*BenchTest suite).
#   minimal-versions (not a release gate: transitive deps float, so an
#            upstream release can break it) workspace narrowed to crates/*,
#            `cargo +nightly-2026-08-29 update -Z direct-minimal-versions`, then
#            `cargo check --all-features` of the 5 published crates and the unit
#            tests of all but the macro — keeps
#            direct-dependency lower bounds honest (tokio >= 1.55, what the
#            manifests ask for and the release the host-thread refusal probe
#            in `runtime/host.rs` is tested against (`task::try_id` alone
#            needs 1.41); proc-macro2 >= 1.0.100 for `Span::local_file`)
#   fuzz-build (not a release gate) `cargo fuzz build` of fuzz/ on pinned nightly
#   native-image (native-image.yml, workflow_dispatch only, never a gate)
#            GraalVM CE 25 `-PnativeImage :demo-app:nativeCompile`, and
#            `:demo-reactive-app:nativeCompile` (WebFlux) beside it (bridge +
#            plugin as --include-build, no mavenLocal) + scripts/native-image-smoke.sh
#            (direct / overflow / sync / async-on-virtual-threads / SSE /
#            bidirectional / 422 / panic). Local Windows needs MSVC (vcvars64).
# Fuzz workflow (.github/workflows/fuzz.yml, weekly + workflow_dispatch, never a
# gate): runs every fuzz/ target for a bounded time (default 600 s each) and
# uploads crash reproducers; its `map-leaf-oracle` job runs the long (2500-case)
# rustc oracle of `vespera_macro` (`cargo test` runs a fixed-seed slice of 400). Dependabot (.github/dependabot.yml): weekly grouped
# minor/patch PRs for cargo, the three Gradle builds, bun and github-actions
# (dtolnay/rust-toolchain + changepacks/action are branch-pinned → ignored).
# Third-party actions are pinned to commit SHAs, the tarpaulin container to
# `<version>@sha256:<digest>`, and the Gradle wrappers twice: every job that
# runs a gradlew starts with gradle/actions/wrapper-validation (the committed
# gradle-wrapper.jar files) and each gradle-wrapper.properties carries the
# distribution's `distributionSha256Sum` (bump it with distributionUrl, from
# services.gradle.org/distributions/gradle-<v>-bin.zip.sha256).
# Gradle downloads are the known flake (Maven Central answers 429): every such
# job restores ~/.gradle through .github/actions/gradle-home, and exactly one
# job saves it: the JDK 17 legs of jni-e2e, on main, after all of their steps
# passed. Never `cache: gradle` / setup-gradle's `basic`: without restore keys
# each version bump started from an empty cache, and `basic` saves after a
# failed job too (an entry is immutable, so a half-filled one made every later
# run download the rest). These rules, the pins, a `timeout-minutes` on every
# job and the gate list above are locked by scripts/workflows.test.ts.
# The version PR (changepacks/main): GITHUB_TOKEN pushes to it, so its
# `pull_request` runs wait for an approval nobody gives, and a merge turns them
# into failures without a job. The release job dispatches CI on the branch
# instead and deletes the waiting runs. Workflows default to
# `permissions: contents: read`. After changepacks publishes (even partially),
# the release job runs scripts/release-artifacts.sh: it collects the published
# .crate files (sha256 checked against crates.io) + JARs and regenerates the
# SBOMs from the released commit in a temp worktree — that commit is the one
# every published crate's .cargo_vcs_info.json names (they must agree; HEAD
# only when no crate was published). Every per-package step (download,
# checksum, JAR, SBOM — scripts/sbom.sh also keeps going past a package it
# cannot describe) is isolated: a package that fails is skipped, the rest are
# still collected (the step output `any` is written on every exit), then
# uploaded as the `release-attestation-subjects` artifact. Only the separate `attest` job
# (needs: changepacks; no checkout) has `id-token: write` + `attestations: write` —
# the release job runs the unpinned changepacks CLI + build code and must not mint
# OIDC tokens. The `attest` job runs two shell steps besides GitHub's own actions
# (`actions/download-artifact` fetching `release-attestation-subjects`, and the
# attest actions): a manifest read that validates every row first (paths must be the
# names this script writes under artifacts/ and sbom/, no `..`, no absolute path,
# a missing file fails the job) and a best-effort SBOM upload to the releases. It runs
# actions/attest-build-provenance (all files) + one actions/attest SBOM
# attestation per package and attaches the SBOMs to the GitHub releases (best
# effort); "Re-run failed jobs" re-attests without publishing again.
# Re-attest an already published release (attest job never ran / failed for
# good, e.g. 0.6.0): .github/workflows/reattest.yml (workflow_dispatch on main,
# input `version`) runs `scripts/release-artifacts.sh --from-registries <v>`
# (downloads crates.io / Maven Central / Plugin Portal files with checksum
# checks; released commit = the seven changepacks tags `<name>(<path>)@<v>`,
# which must agree and match each crate's .cargo_vcs_info.json; SBOMs from the
# current scripts/sbom.sh on that commit), then a copy of the `attest` job
# (keep in sync). Verify with --signer-workflow .../reattest.yml (SECURITY.md).
# vespera-bridge also publishes its SBOM to Maven Central (classifier
# `cyclonedx`); the Gradle plugin's is NOT on its publication (the Plugin Portal
# rejects JSON artifacts). User-facing verification: SECURITY.md.
# Rust BRANCH coverage (observational — the rust-branch-coverage CI job, which
# never gates). tarpaulin cannot measure it at all: `--branch` is literally
# "NOT IMPLEMENTED". cargo-llvm-cov can, on nightly. Read it as a trend only —
# rust-lang/rust#124118 does not instrument `?`, `.await`, match arms /
# or-patterns, or ANY macro-expanded branch, so vespera_macro's generated code
# is dropped from the denominator rather than reported as uncovered.
# `--branch` goes on the instrumented run; `report` rejects it.
cargo +nightly llvm-cov --branch --workspace --no-fail-fast --no-report
cargo llvm-cov report --summary-only \
  --ignore-filename-regex '(benches|examples|vespera_jni)'
```
