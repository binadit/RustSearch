# Release procedure on local hardware

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Build, test and sign locally. Hosted workflows stay disabled. Keep signing keys, notary credentials and binary output outside Git. Generate releases on Apple Silicon from a clean checkout after updating package versions, lockfile, examples, compatibility notes and OpenAPI. Keep the existing public tag and downloads intact when publishing a new version.

1. Install the Rust toolchain, Apple build tools, Python 3, jq, Zig and cargo-zigbuild. Install the targets with `rustup target add aarch64-apple-darwin x86_64-unknown-linux-musl aarch64-unknown-linux-musl`.
2. Run `./check.sh`. Test with the official client and the reference OpenSearch server on disposable local data. Review `cargo audit`, the release notes and generated dependency notices.
3. Set `RUSTSEARCH_SIGN_IDENTITY` to an authorized Developer ID Application identity and `RUSTSEARCH_NOTARY_PROFILE` to a local notarytool Keychain profile name. Run `bash packaging/build.sh`. This submits only the signed CLI to Apple for notarization. The build writes archives and checksums to `target/dist/<version>` and regenerates the installer, formula and cask. Use a fresh output directory for each build.
4. Verify the hashes and signatures, extract each build in a clean environment and check version, health, document creation, search, dashboard, permissions and recovery. Use local Linux x86-64 and ARM64 test instances. Review the generated files, commit and push. Verify the remote revision before tagging it.
5. Publish verified archives, the installer and checksums as a GitHub prerelease. Verify the public downloads, run the documented Homebrew and Linux installation commands and rerun `benchmarks/agent.sh` against the installed CLI. Leave unsupported architectures and unresolved compatibility gaps explicit.
