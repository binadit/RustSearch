#!/bin/sh
# Install a pinned release without elevated privileges or package-manager changes.
set -eu
version='0.2.0-beta.3'
[ "$(uname -s)" = Linux ] || { echo "Use Homebrew or build from source on macOS." >&2; exit 1; }
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64; expected='6857215ab992880b86edd7bbacc2419188561af60f0e74bef480c9116e02a479' ;;
  aarch64|arm64) arch=aarch64; expected='c22f26ed1879c352769d09cae0ed27a722d94d787a67beacdb730508f2a5d281' ;;
  *) echo "Unsupported CPU. Build from source." >&2; exit 1 ;;
esac
for tool in curl sha256sum tar gzip mktemp install cmp mkdir rm chmod mv; do
  command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
bin=${RUSTSEARCH_BIN_DIR:-"$HOME/.local/bin"}
case "$bin" in /*) ;; *) echo "Use an absolute RUSTSEARCH_BIN_DIR." >&2; exit 1;; esac
mkdir -p "$bin"
tmp=$(mktemp -d "$bin/.rustsearch.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
asset="rustsearch-$version-linux-$arch.tar.gz"
curl --proto '=https' --proto-redir '=https' -fLsS --retry 3 "https://github.com/binadit/RustSearch/releases/download/v$version/$asset" -o "$tmp/release.tar.gz"
(cd "$tmp" && printf '%s  release.tar.gz\n' "$expected" | sha256sum -c -)
tar -xzf "$tmp/release.tar.gz" -C "$tmp" rustsearch LICENSE THIRD-PARTY-NOTICES.txt
chmod 755 "$tmp/rustsearch"
[ "$("$tmp/rustsearch" --version)" = "rustsearch $version" ] || exit 1
if [ -e "$bin/rustsearch" ] || [ -L "$bin/rustsearch" ]; then
  if [ -L "$bin/rustsearch" ] || [ ! -f "$bin/rustsearch" ]; then
    echo "Refusing to overwrite a link or non-file." >&2
    exit 1
  fi
  if ! cmp -s "$tmp/rustsearch" "$bin/rustsearch" && [ "${RUSTSEARCH_REPLACE:-0}" != 1 ]; then
    echo "Existing binary differs. Keep a backup and set RUSTSEARCH_REPLACE=1 to upgrade." >&2
    exit 1
  fi
fi
licenses="${XDG_DATA_HOME:-$HOME/.local/share}/rustsearch/licenses/$version"
mkdir -p "$licenses"
install -m 644 "$tmp/LICENSE" "$tmp/THIRD-PARTY-NOTICES.txt" "$licenses/"
mv -f "$tmp/rustsearch" "$bin/rustsearch"
printf 'Installed RustSearch %s at %s/rustsearch\n' "$version" "$bin"
# shellcheck disable=SC2016
printf 'Run "%s/rustsearch" --data "$HOME/.local/share/rustsearch/data" --bind 127.0.0.1:19264\n' "$bin"
