# Release procedure on local hardware

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Build, test and sign locally. Hosted workflows stay disabled. Keep signing keys, notary credentials and binary output outside Git. Generate releases on Apple Silicon from a clean checkout after updating package versions, lockfile, examples, compatibility notes and OpenAPI. Keep the existing public tag and downloads intact when publishing a new version.

1. Install the Rust toolchain, Apple build tools, Python 3, jq, Zig and cargo-zigbuild. Install the targets with `rustup target add aarch64-apple-darwin x86_64-unknown-linux-musl aarch64-unknown-linux-musl`.
2. Run `./check.sh`. Test with the official client and the reference OpenSearch server on disposable local data. Review `cargo audit`, the release notes and generated dependency notices.
3. Set `RUSTSEARCH_SIGN_IDENTITY` to an authorized Developer ID Application identity and `RUSTSEARCH_NOTARY_PROFILE` to a local notarytool Keychain profile name. Run `bash packaging/build.sh`. This submits only the signed CLI to Apple for notarization. The build writes archives and checksums to `target/dist/<version>` and regenerates the installer, formula and cask. The script sets CARGO_TARGET_DIR to the checkout’s target directory so the signer and archiver use the same Cargo output. It refuses to overwrite an existing version directory. After a failed attempt, retain the previous output separately before retrying. Run `bash benchmarks/release-staging.sh` to check this behavior offline. The test runs the generated Linux installer against both local archives using shell fixtures and simulated platform and download commands. It checks license installation, replacement consent and rejection of altered archives. Real binaries and network downloads still require separate verification.
4. Verify the hashes and signatures, extract each build in a clean environment and check version, health, document creation, search, dashboard, permissions and recovery. Use local Linux x86-64 and ARM64 test instances. Review the generated files, commit and push. Verify the remote revision before tagging it.
5. Publish verified archives, the installer and checksums as a GitHub prerelease. Verify the public downloads, run the documented Homebrew and Linux installation commands and rerun `benchmarks/agent.sh` against the installed CLI. Leave unsupported architectures and unresolved compatibility gaps explicit.

## Verify the published Linux beta

On a disposable native Linux host, run the following as a regular user with
Bash, curl, jq, tar, gzip, GNU coreutils and an executable /tmp. This
opt-in network test downloads the public 0.2.0-beta.3 installer, verifies
its SHA-256 against the tagged script before execution and relies on its
pinned archive digest. Review both pins before changing releases.

```sh
bash benchmarks/linux-prerelease.sh --download
```

The test uses a temporary home and ephemeral loopback port. It checks the
version and license files, starts the server twice on the same temporary
data, and requires exact keyword search to distinguish 0001 from 1 before
and after restart. It prints the installed file hashes for comparison with
the release archive. For beta.3 a native x86-64 run as an unprivileged user
matched the staged executable (SHA-256
`e5eab22c5b2554ff8d1ef1dc25a06254dc923de84c4b7cddbaf655903ef7042c`), and an
ARM64 run in a Fedora 44 container matched its executable (SHA-256
`dade607d4173c4406840d3c33be912c1734260e9c758cdfaa6f559bc2934e4fc`). Both
matched the license and notice files. The beta.1 x86-64 run matched
`c7def111560aaafbc454356b85a1f9b82e5f7ebb7db40b53ac3108a0949dae3e`. Repeat
for future builds. A minimal container may lack cmp, which the installer
requires, and jq and runuser, which this test uses.
This test does not exercise a live upgrade or the current main executable.

## Verify local release pins

From the repository root, run `node benchmarks/release-pins.mjs target/dist/0.2.0-beta.1`
with the retained release directory, or substitute the version of a new build.
The check hashes the three binary archives and the staged installer, checks
the manifest and compares the checkout's formula, cask and installer with
the packaging templates rendered from those hashes and the directory version.
The Intel Mac source build has a version tag only.

The retained beta.1 manifest includes the earlier Mac build. The notarized
archive uses its own adjacent `.sha256` file. The beta.1 installer is checked
against its tagged SHA-256 because main expanded the tool preflight.
Keep both historical files intact. Run the check before publishing from a
trusted checkout. It tests local consistency only. Verify signatures,
published downloads and actual Homebrew installation separately.
