#!/usr/bin/env bash
# Exercise staging with text fixtures only. No Cargo, credentials or signing tools.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{packaging,server,Formula,Casks,mock}
cp packaging/{build.sh,*.in} "$work/packaging/"
cp LICENSE "$work/"
cd "$work"
echo 'version = "1.2.3"' >server/Cargo.toml
cat >mock/python3 <<'SH'
#!/bin/sh
echo current
SH
cat >mock/cargo <<'SH'
#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
  if [ "$1" = --target ]; then
    shift
    dest="$CARGO_TARGET_DIR/$1/release"
    mkdir -p "$dest"
    echo "$1" >"$dest/rustsearch"
  fi
  shift
done
SH
chmod +x mock/*
cat >packaging/sign-macos.sh <<'SH'
set -eu
mkdir -p target/signed/release
cp target/aarch64-apple-darwin/release/rustsearch target/signed/release/
SH
export PATH="$PWD/mock:$PATH" CARGO_TARGET_DIR="$PWD/other"
for target in aarch64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  mkdir -p "target/$target/release"
  echo stale >"target/$target/release/rustsearch"
done
out=target/dist/1.2.3
bash packaging/build.sh >/dev/null
verify() {
  local asset="$out/rustsearch-1.2.3-$1.tar.gz"
  [[ $(tar -xOzf "$asset" rustsearch) == "$2" ]] || {
    echo "$1 packaged a stale executable" >&2
    exit 1
  }
  [[ $(tar -xOzf "$asset" THIRD-PARTY-NOTICES.txt) == current ]]
}
verify macos-aarch64-notarized aarch64-apple-darwin
verify linux-aarch64 aarch64-unknown-linux-musl
verify linux-x86_64 x86_64-unknown-linux-musl
echo retained >"$out/THIRD-PARTY-NOTICES.txt"
if bash packaging/build.sh >log 2>&1; then
  echo 'Reused an existing release directory' >&2
  exit 1
fi
grep -q 'Refusing to reuse' log
[[ $(cat "$out/THIRD-PARTY-NOTICES.txt") == retained ]]
echo 'Release staging checks passed'
