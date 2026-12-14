#!/usr/bin/env bash
# Exercise the Linux preflight without a network or an installed executable.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for missing in gzip cmp; do
  mock=$work/$missing
  mkdir "$mock"
  cat >"$mock/uname" <<'SH'
#!/bin/sh
case "$1" in
  -s) echo Linux ;;
  -m) echo x86_64 ;;
  *) exit 2 ;;
esac
SH
  chmod +x "$mock/uname"
  for name in curl sha256sum tar gzip mktemp install cmp mkdir rm chmod mv; do
    if [[ $name != "$missing" ]]; then
      ln -s "$mock/uname" "$mock/$name"
    fi
  done
  for script in install.sh packaging/install.sh.in; do
    rc=0
    output=$(PATH="$mock" HOME="$work" /bin/sh "$script" 2>&1) || rc=$?
    if [[ $rc != 1 || $output != "Missing $missing" ]]; then
      echo "$script failed the missing $missing preflight" >&2
      exit 1
    fi
  done
done
echo 'Linux installer dependency checks passed'
