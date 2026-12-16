#!/usr/bin/env bash
# Release host: Apple Silicon macOS with Rust, cargo-zigbuild, Python 3 and Zig.
set -euo pipefail
cd "$(dirname "$0")/.."
# The signer and both Linux archives consume files from this exact tree.
export CARGO_TARGET_DIR="$PWD/target"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' server/Cargo.toml)
out="target/dist/$version"
mkdir -p target/dist
if ! mkdir "$out"; then
  echo "Refusing to reuse or overwrite $out. Choose a fresh release directory." >&2
  exit 1
fi
python3 packaging/notices.py >"$out/THIRD-PARTY-NOTICES.txt"
cargo build --locked --release -p rustsearch-server --target aarch64-apple-darwin
cargo zigbuild --locked --release -p rustsearch-server --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
archive() {
  local asset="$out/rustsearch-$version-$1.tar.gz"
  COPYFILE_DISABLE=1 tar -czf "$asset" LICENSE -C "$PWD/$out" THIRD-PARTY-NOTICES.txt -C "$PWD/target/$2/release" rustsearch
  shasum -a 256 "$asset" | awk '{print $1}'
}
bash packaging/sign-macos.sh
mac=$(archive macos-aarch64-notarized signed)
arm=$(archive linux-aarch64 aarch64-unknown-linux-musl)
intel=$(archive linux-x86_64 x86_64-unknown-linux-musl)
render() {
  sed -e "s/@VERSION@/$version/g" -e "s/@MAC_ARM@/$mac/g" -e "s/@LINUX_ARM@/$arm/g" -e "s/@LINUX_X86@/$intel/g" "$1" >"$2"
}
render packaging/install.sh.in install.sh
render packaging/formula.rb.in Formula/rustsearch.rb
render packaging/cask.rb.in Casks/rustsearch-cli.rb
chmod +x install.sh
cp install.sh "$out/"
(cd "$out" && shasum -a 256 ./*.tar.gz install.sh >SHA256SUMS && shasum -a 256 -c SHA256SUMS)
