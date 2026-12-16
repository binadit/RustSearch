#!/usr/bin/env bash
# Exercise staging with text fixtures only. No Cargo, credentials or signing tools.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{packaging,server,Formula,Casks,mock}
cp packaging/{build.sh,*.in} "$work/packaging/"
cp LICENSE benchmarks/release-pins.mjs "$work/"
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
    printf '%s\n' '#!/bin/sh' "# $1" '[ "$1" = --version ] && echo "rustsearch 1.2.3"' >"$dest/rustsearch"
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
  tar -xOzf "$asset" rustsearch | cmp - "target/$2/release/rustsearch" || {
    echo "$1 packaged a stale executable" >&2
    exit 1
  }
  [[ $(tar -xOzf "$asset" THIRD-PARTY-NOTICES.txt) == current ]]
}
verify macos-aarch64-notarized aarch64-apple-darwin
verify linux-aarch64 aarch64-unknown-linux-musl
verify linux-x86_64 x86_64-unknown-linux-musl
node release-pins.mjs "$out"
reject_pin() {
  local file=$1 pattern=$2
  mv "$file" saved
  sed "$pattern" saved >"$file"
  if node release-pins.mjs "$out" >log 2>&1; then
    echo "Accepted changed $file" >&2
    exit 1
  fi
  grep -Fq "Release pin mismatch: $file" log
  mv saved "$file"
}
reject_pin Casks/rustsearch-cli.rb 's/version "1.2.3"/version "1.2.4"/'
reject_pin Formula/rustsearch.rb 's/sha256 "/sha256 "0/'
reject_pin install.sh 's/expected=/expected=0/'
# Run the actual rendered installer with a local-only substitute for curl.
cat >mock/uname <<'SH'
#!/bin/sh
case "$1" in
  -s) echo Linux ;;
  -m) echo "$CPU" ;;
  *) exit 2 ;;
esac
SH
cat >mock/curl <<'SH'
#!/bin/sh
set -eu
asset="rustsearch-1.2.3-linux-$CPU.tar.gz"
[ "$8" = "https://github.com/binadit/RustSearch/releases/download/v1.2.3/$asset" ]
[ "$9" = -o ]
cp "$DIST/$asset" "${10}"
SH
chmod +x mock/{uname,curl}
if ! command -v sha256sum >/dev/null; then
  printf '%s\n' '#!/bin/sh' 'exec shasum -a 256 "$@"' >mock/sha256sum
  chmod +x mock/sha256sum
fi
export DIST="$PWD/$out" LC_ALL=C
for CPU in x86_64 aarch64; do
  export CPU HOME="$PWD/test $CPU"
  unset RUSTSEARCH_REPLACE RUSTSEARCH_BIN_DIR XDG_DATA_HOME
  bin="$HOME/.local/bin/rustsearch"
  licenses="$HOME/.local/share/rustsearch/licenses/1.2.3"
  /bin/sh "$out/install.sh" >log
  [[ $("$bin" --version) == 'rustsearch 1.2.3' ]]
  cmp "$bin" "target/$CPU-unknown-linux-musl/release/rustsearch"
  cmp LICENSE "$licenses/LICENSE"
  cmp "$out/THIRD-PARTY-NOTICES.txt" "$licenses/THIRD-PARTY-NOTICES.txt"
  echo previous >"$bin"
  if /bin/sh "$out/install.sh" >log 2>&1; then
    echo 'Replaced existing installation without opt-in' >&2
    exit 1
  fi
  grep -q 'Existing binary differs' log
  [[ $(cat "$bin") == previous ]]
  RUSTSEARCH_REPLACE=1 /bin/sh "$out/install.sh" >log
  cmp "$bin" "target/$CPU-unknown-linux-musl/release/rustsearch"
  echo corrupt >>"$out/rustsearch-1.2.3-linux-$CPU.tar.gz"
  if RUSTSEARCH_REPLACE=1 /bin/sh "$out/install.sh" >log 2>&1; then
    echo 'Accepted changed archive' >&2
    exit 1
  fi
  grep -q 'FAILED' log
  cmp "$bin" "target/$CPU-unknown-linux-musl/release/rustsearch"
done
echo retained >"$out/THIRD-PARTY-NOTICES.txt"
if bash packaging/build.sh >log 2>&1; then
  echo 'Reused an existing release directory' >&2
  exit 1
fi
grep -q 'Refusing to reuse' log
[[ $(cat "$out/THIRD-PARTY-NOTICES.txt") == retained ]]
echo 'Release staging checks passed'
