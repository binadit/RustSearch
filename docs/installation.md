# Install RustSearch on macOS or Linux

RustSearch is a local HTTP search engine. You need Git, Rust with Cargo and a native linker to build it. The resulting executable runs without a JVM, Docker or a separate database. Use a trusted local machine. This preview has no authentication or TLS.

## 1. Prepare the build tools

On macOS install Apple Command Line Tools with `xcode-select --install` if missing. On Debian or Ubuntu use `sudo apt-get install build-essential git curl ca-certificates`. On other Linux distributions install the equivalent C/C++ toolchain, Git and curl.

Install Rust using [rustup](https://rustup.rs/) if needed. The tested toolchain is 1.98.1. The commands below use the default Cargo home and isolate the toolchain choice to this build.

```sh
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
rustup toolchain install 1.98.1 --profile minimal
git clone https://github.com/binadit/RustSearch.git
cd RustSearch
cargo +1.98.1 install --locked --path server
rustsearch --help
```

For a local build without installing on PATH, use `cargo +1.98.1 build --locked --release -p rustsearch-server` and run `./target/release/rustsearch` instead.

## 2. Start a private test index

```sh
mkdir -p "$HOME/.local/share/rustsearch"
rustsearch --data "$HOME/.local/share/rustsearch/demo" --bind 127.0.0.1:19264
```

Leave this terminal open. From a second terminal run the following check.

```sh
curl -fsS http://127.0.0.1:19264/healthz
```

Expect `{"ok":true}`. Follow the [ticket example](../README.md#index-and-search-json-in-three-requests) to check writing and searching. Use Ctrl+C to stop. Restart with the same directory to reopen the index. Use a separate data directory for each instance. Never point RustSearch at an OpenSearch or Sedes data directory.

## 3. Verify and update

Record the build with `git rev-parse HEAD`. Before an update, stop the server, keep the old executable and copy the data directory. Keep the original JSON as well. In the checkout run `git pull --ff-only` and repeat the install command. Try the new binary on a copy first. Check known searches before switching. To roll back, use the saved binary and its matching data copy. Replay any subsequent writes from your original data.

| Symptom | Action |
| --- | --- |
| Command not found | Check `cargo install --list` and add the Cargo bin directory to PATH in this terminal. |
| Address in use | Change the port in both the server command and the client. The default is 9200. |
| Data directory locked | Stop the other process using that directory or choose a fresh directory. |
| Unknown field | The first document or batch fixes the mapping. Create a fresh index with all fields and import the original JSON again. |
| HTTP 429 | Reduce concurrency and retry reads with backoff. Check item results before repeating writes. |

## Development checks

With the default Rust toolchain selected, install rustfmt and Clippy using `rustup component add rustfmt clippy` and cargo-audit using `cargo install --locked cargo-audit`. Install Bash, curl, jq, ps and Node.js 22.13+ with node:sqlite. Run `./check.sh` from the checkout. The tests use temporary loopback ports. Java is only relevant if you separately start an OpenSearch reference server for comparisons.

## Building Sedes?

The Sedes build pulls the pinned RustSearch counter library using Cargo. The Sedes release already contains it. Installing or starting this HTTP server is optional and does not change Sedes search behavior.
