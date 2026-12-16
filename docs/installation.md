# Install RustSearch on macOS or Linux

RustSearch is designed as an alternative to OpenSearch for local full-text search.

RustSearch is a local HTTP search engine. You need Git, Rust with Cargo and a native linker to build it. The resulting executable runs without a JVM, Docker or a separate database. Use a trusted local machine. The CLI supports [optional bearer tokens](../README.md#control-local-access). The listener uses plaintext HTTP on loopback.

See [local Docker images](container.md) to package a locked Linux build from main. The image listens inside its own network namespace.

## Install the 0.2.0-beta.1 prerelease

### Homebrew on Apple Silicon

```sh
brew tap binadit/rustsearch https://github.com/binadit/RustSearch.git
brew install --cask binadit/rustsearch/rustsearch-cli
rustsearch --version
```

This cask uses the Developer ID signed and Apple-notarized command-line binary. The original beta archive without the `-notarized` suffix is superseded. Verify the signed archive with the matching .sha256 file on the release page.

The tap lives in the same repository as the code. With the tap installed, Linux and Intel macOS users can use `brew install binadit/rustsearch/rustsearch`. Choose one installation method to avoid duplicate executables. The Apple Silicon cask and Linux installer use SHA-256 checked release archives. Intel macOS uses the tagged Rust sources and requires a compiler. Intel macOS has not been tested on hardware. If you already installed with Cargo, check `command -v rustsearch` before updating.

### Linux x86-64 or ARM64

```sh
curl -fsSL https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.1/install.sh | sh
```

The installer needs curl, tar, gzip, sha256sum, cmp, install and mktemp. It selects a static Linux executable, verifies its archive against a pinned digest and checks the version before replacing a file. No root privileges, system service or shell profile edits are needed. Start it with `"$HOME/.local/bin/rustsearch" --help` or add that directory to PATH.

For a reviewable installation, download [the script](https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.1/install.sh) first, inspect it and run `sh install.sh`. Pick an absolute alternate path with `RUSTSEARCH_BIN_DIR=/path/to/bin sh install.sh`. To upgrade, keep the old binary and data copy before using `RUSTSEARCH_REPLACE=1 sh install.sh`. The installer refuses to overwrite symlinks. Checksums cover download integrity. They are not independent publisher signatures.

## Build from source

The example pins the published beta. To build `main` as in the README, omit the `git switch --detach` line. The development branch includes multi-search, numeric metrics and local active/passive failover. Build in the checkout to preserve any installed release. Use a separate, disposable data directory for each build.

On macOS install Apple Command Line Tools with `xcode-select --install` if missing. On Debian or Ubuntu use `sudo apt-get install build-essential git curl ca-certificates`. On other Linux distributions install the equivalent C/C++ toolchain, Git and curl.

Install Rust using [rustup](https://rustup.rs/) if needed. The tested toolchain is 1.98.1. The commands below use the default Cargo home and isolate the toolchain choice to this build.

```sh
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
rustup toolchain install 1.98.1 --profile minimal
git clone https://github.com/binadit/RustSearch.git
cd RustSearch
git switch --detach v0.2.0-beta.1
cargo +1.98.1 build --locked --release -p rustsearch-server --target-dir target
./target/release/rustsearch --version
./target/release/rustsearch --help
```

Expect `rustsearch 0.2.0-beta.1` for the tag or `rustsearch 0.2.0-beta.1+main` for this checkout. Record `git rev-parse HEAD` as well. Several development revisions can share a version string. For a build from an exported source tree, start at the Cargo command and record the archive revision separately.

## Start a private test index

The example uses the executable built above. For a Homebrew or Linux installation, replace `./target/release/rustsearch` with the installed command or its absolute path. Keep the printed directory path for the restart test.

```sh
demo=$(mktemp -d)
printf 'Demo directory: %s\n' "$demo"
./target/release/rustsearch --data "$demo" --bind 127.0.0.1:19264
```

Leave this terminal open. From a second terminal run the following check.

```sh
curl -fsS http://127.0.0.1:19264/healthz
```

Expect `{"ok":true}`. Follow the [ticket example](../README.md#index-and-search-json-in-three-requests) to check writing and searching. Use Ctrl+C to stop. Restart with the same directory to reopen the index. Use a separate data directory for each instance. Never point RustSearch at another application’s data directory.

## Verify and update

Record the build with `git rev-parse HEAD`. Before an update, stop the server, keep the old executable and copy the data directory. Keep the original JSON as well. For a source installation fetch tags with `git fetch --tags`, switch to a reviewed tag and repeat the locked build. Try the new binary on a copy first. Check known searches before switching. To roll back, use the saved binary and its matching data copy. Replay any subsequent writes from your original data.

| Symptom | Action |
| --- | --- |
| Command not found | For a local build run `./target/release/rustsearch` from the checkout. For an installed command check `command -v rustsearch` and your PATH. |
| Address in use | Change the port in both the server command and the client. The default is 9200. |
| Data directory locked | Stop the other process using that directory or choose a fresh directory. |
| Unknown field | Automatic mappings can add fields on later writes. Check the field name and `GET /{index}/_mapping`. For a strict mapping or a type change, create a fresh index and import the original JSON again. |
| HTTP 429 | Reduce concurrency and retry reads with backoff. Check item results before repeating writes. |

## Development checks

With the default Rust toolchain selected, install rustfmt and Clippy using `rustup component add rustfmt clippy` and cargo-audit using `cargo install --locked cargo-audit`. Install Python 3 for the release notice fixtures, Ruby with its standard library for the offline route checks, Bash, OpenSSL, curl, jq, ps, either `sha256sum` or `shasum`, and Node.js 22.13+ with node:sqlite. Run `./check.sh` from the checkout. The tests use temporary loopback ports. Java is only relevant if you separately start an OpenSearch reference server for comparisons.

## Release provenance and maintenance

Record the source commit, Cargo.lock, Rust toolchain, target, archive
SHA-256 and executable SHA-256 for each release. Keep published tags
and binaries immutable. Use a new version for a changed release and
record compatibility, migration and rollback steps. A development
version ending in `+main` identifies no unique build. Review the
[reporting and maintenance policy](../SECURITY.md) before publishing.

Run these from the root with dependencies already cached:

```sh
mkdir -p target
python3 -B benchmarks/check_notices.py
CARGO_NET_OFFLINE=true python3 -B packaging/notices.py > target/THIRD-PARTY-NOTICES.txt
```

The generator combines the
locked normal server dependency trees for four target triples. That
inventory can include more packages than any individual binary. The
review at c3062c2 found 143 third-party packages. Release archives carry
the project LICENSE and the generated notices. Check these inputs when
updating dependencies:

- Rust Stemmers 1.2.0 includes Snowball algorithms. Keep the algorithm
  license alongside the crate license. Regex Syntax 0.8.12 and
  Unicode Ident 1.0.27 include Unicode tables with separate terms.
  The generator checks those three files by version, path and SHA-256.
- The generator pins supplementary DataSketches LICENSE and NOTICE,
  the Apache license selected for htmlescape and the upstream Tantivy
  license for recognized subcrate revisions. Review upstream changes
  before replacing any pin.
- Jiff uses a bundled time zone database. The reviewed jiff-tzdb 1.0.0
  contains 2026f. Check its data provenance separately from the Rust
  wrapper's license when upgrading. Recheck named-zone boundaries.
- The dictionary decompounder accepts a caller's word list. Vector
  requests supply numbers. The release includes no pretrained model
  weights or external decompounding dictionary. Review any new assets
  and their redistribution terms before inclusion.

Cargo notices cover neither the compiler runtime nor the source-only
[route inventory](plan.md) derived from the OpenSearch API specification.
Review their upstream terms and any accompanying NOTICE files separately.

### Source and toolchain review, 16 December 2026

The [source NOTICE](../NOTICE) retains the OpenSearch attribution for
the generated route and extension summaries. The upstream
[license](https://github.com/opensearch-project/opensearch-api-specification/blob/1687111aaf6d3983811be203b021bfb3fbd814b6/LICENSE.txt)
and [notice](https://github.com/opensearch-project/opensearch-api-specification/blob/1687111aaf6d3983811be203b021bfb3fbd814b6/NOTICE.txt)
are pinned by the [inventory test](../benchmarks/extensions.rb).
Use a full upstream checkout, including both files. The tables are
source documentation outside the server archives.

The [IANA 2026f data archive](https://data.iana.org/time-zones/releases/tzdata2026f.tar.gz)
had SHA-256 `01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d`.
Its LICENSE identifies the data as public domain. The three exceptional
C and manual files listed there were absent from this data archive.
The Jiff wrapper has separate terms included in the Cargo notices.
This checks the upstream data revision named by Jiff, without reproducing
the compressed TZif files.

For Rust 1.98.1 the installed standard library inventory at
`$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html` had
SHA-256 `68129500b616d5838629e68f55ff3aed5e096dacf60ce9eb41bbe599a563afa6`.
It lists Apache-2.0 or MIT as the default with individual exceptions.
Preserve the toolchain-specific inventory for release review. Check
target-specific runtime and linker components separately before shipping
new binaries. The Cargo dependency count alone does not identify them.
