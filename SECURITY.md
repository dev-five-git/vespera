# Security Policy

## Reporting a vulnerability

Please **do not** open a public issue, discussion or pull request for a
security problem.

- **Preferred:** report it privately through GitHub —
  [Security → Report a vulnerability](https://github.com/dev-five-git/vespera/security/advisories/new)
  (private vulnerability reporting is enabled for this repository).
- **Alternatively:** email <contact@devfive.kr> with "vespera security" in the
  subject.

Include the affected package(s) and version(s), a description of the impact, and
a reproduction (a minimal route / wire request / Java snippet is ideal). We will
acknowledge the report, keep you informed while we work on a fix, and credit you
in the advisory unless you prefer otherwise. Please give us a reasonable time to
release a fix before disclosing the issue publicly.

## Supported versions

Vespera is pre-1.0. All seven packages (the five crates, `kr.devfive:vespera-bridge`
and the `kr.devfive.vespera-bridge` Gradle plugin) are released together under one
version, and security fixes land in the **latest released version** only.

## Verifying releases

Every release is built and published by the `changepacks` job of
[`.github/workflows/CI.yml`](.github/workflows/CI.yml) on `main`, only after every
job in its `needs:` list passed: lints, the MSRV, the dependency policy, the
SBOMs, the test suites on Linux (100 % line coverage), Windows, macOS and Alpine,
the compile-time cache comparison, the JNI end-to-end tests on every supported
platform, Miri, loom and the per-package feature builds. The other gates (`semver`,
`bench`, `jni-bench-gate`, `rust-branch-coverage`, `minimal-versions`, `fuzz-build`,
`native-image`) do not gate a release. For releases published after 0.5.0, the
`attest` job of the same workflow run then records
[GitHub artifact attestations](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations)
(signed with Sigstore) for exactly the files that were published. Only that job
can request the signing token. Besides GitHub's own actions (`actions/download-artifact`,
which fetches the release job's `release-attestation-subjects` artifact, and the attest
actions) it runs two shell steps and nothing else: it reads the release job's manifest and rejects any
row whose paths are not the file names `scripts/release-artifacts.sh` writes (no
`..`, no absolute path; a missing file fails the job before anything is attested),
and it uploads the SBOMs to the GitHub releases on a best-effort basis
(`contents: write`). It checks out no repository code:

| Package | Attested files | SBOM (CycloneDX JSON) |
|---|---|---|
| crates `vespera`, `vespera_core`, `vespera_macro`, `vespera_inprocess`, `vespera_jni` | the `.crate` uploaded to crates.io | GitHub release asset `<crate>-<version>.cdx.json` |
| `kr.devfive:vespera-bridge` | main, `-sources`, `-javadoc` JARs | Maven Central classifier `cyclonedx` (`vespera-bridge-<version>-cyclonedx.json`) and GitHub release asset |
| `kr.devfive:vespera-bridge-gradle-plugin` | main, `-sources`, `-javadoc` JARs | GitHub release asset `vespera-bridge-gradle-plugin-<version>-cyclonedx.json` |

Two kinds of attestation exist for each package:

- **Build provenance** (SLSA v1, the default predicate) for every published file,
  the SBOMs included: which repository, workflow, commit and run produced it.
- **SBOM attestation** (predicate `https://cyclonedx.org/bom`) binding each
  package's artifact to the CycloneDX SBOM that describes it.

Verify with the [GitHub CLI](https://cli.github.com/) (`gh attestation verify`
checks the Sigstore signature, the certificate identity and the artifact digest).
The commands below use `V=<version>` for the release you depend on. Two signer
rules apply, and the crate command depends on which one matches that version:

- A release whose `attest` job completed is verified with
  `--signer-workflow dev-five-git/vespera/.github/workflows/CI.yml` (the crate
  command below).
- A re-attested release (see the **Re-attested releases** paragraph below) is
  verified with `--signer-workflow dev-five-git/vespera/.github/workflows/reattest.yml`
  instead. Using the `CI.yml` signer on such a version fails with a signer mismatch.

```bash
V=<version>   # the version you depend on

# A crate, exactly as crates.io serves it (CI.yml signer; a re-attested release
# uses the reattest.yml signer block below instead)
curl -fsSLO "https://static.crates.io/crates/vespera/vespera-$V.crate"
gh attestation verify "vespera-$V.crate" --repo dev-five-git/vespera \
  --signer-workflow dev-five-git/vespera/.github/workflows/CI.yml \
  --source-ref refs/heads/main

# The Java bridge from Maven Central (same for vespera-bridge-gradle-plugin)
curl -fsSLO "https://repo1.maven.org/maven2/kr/devfive/vespera-bridge/$V/vespera-bridge-$V.jar"
gh attestation verify "vespera-bridge-$V.jar" --repo dev-five-git/vespera

# Its SBOM attestation, printing the attested CycloneDX document
gh attestation verify "vespera-bridge-$V.jar" --repo dev-five-git/vespera \
  --predicate-type https://cyclonedx.org/bom \
  --format json --jq '.[0].verificationResult.statement.predicate'

# A downloaded SBOM file is itself covered by build provenance
curl -fsSLO "https://repo1.maven.org/maven2/kr/devfive/vespera-bridge/$V/vespera-bridge-$V-cyclonedx.json"
gh attestation verify "vespera-bridge-$V-cyclonedx.json" --repo dev-five-git/vespera
```

`gh attestation verify` exits non-zero when no valid attestation matches the
file's SHA-256, so it can gate a CI pipeline. Maven Central artifacts are also
GPG-signed (`.asc`), as Central requires.

**Re-attested releases.** A release whose `attest` job did not complete (0.6.0:
its SBOMs lacked a CycloneDX `serialNumber`) is attested afterwards by the
manually dispatched [`.github/workflows/reattest.yml`](.github/workflows/reattest.yml)
on `main`. It publishes no package to any registry; it attaches the SBOM files
to the existing GitHub releases (`contents: write`, best effort, `gh release
upload --clobber`) and attests them the same way. It downloads the files the registries serve
(crates.io, checked against the crates.io SHA-256; Maven Central / Gradle Plugin
Portal, checked against their `.sha1`), takes the released commit from the
release tags (cross-checked with each crate's `.cargo_vcs_info.json`),
regenerates the SBOMs from that commit and attests them the same way. Its
attestations name that workflow as the signer, so verify those versions with:

```bash
gh attestation verify "vespera-$V.crate" --repo dev-five-git/vespera \
  --signer-workflow dev-five-git/vespera/.github/workflows/reattest.yml \
  --source-ref refs/heads/main
```

Their build provenance records the re-attestation run, not the original
publish run.

Notes:

- The crate SBOMs are generated with `cargo-cyclonedx` for **all features and all
  targets** (a superset of any single build) and exclude dev-dependencies. The
  Java SBOMs list the published JAR's runtime dependencies — currently none: the
  bridge's Spring / servlet / Micrometer APIs are `compileOnly` and provided by
  your application.
- The same SBOMs are generated on every pull request (CI `sbom` job, artifact
  `sbom`) via [`scripts/sbom.sh`](scripts/sbom.sh).
