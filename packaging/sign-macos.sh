#!/usr/bin/env bash
# Release signing runs only on the maintainer's Mac. Supply a local Keychain profile.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${RUSTSEARCH_SIGN_IDENTITY:?Set the Developer ID Application identity}"
: "${RUSTSEARCH_NOTARY_PROFILE:?Set the notarytool Keychain profile name}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp target/aarch64-apple-darwin/release/rustsearch "$work/rustsearch"
codesign --force --timestamp --options runtime --identifier com.binadit.rustsearch \
  --sign "$RUSTSEARCH_SIGN_IDENTITY" "$work/rustsearch"
codesign --verify --strict "$work/rustsearch"
ditto -c -k --keepParent "$work/rustsearch" "$work/tool.zip"
xcrun notarytool submit "$work/tool.zip" --keychain-profile "$RUSTSEARCH_NOTARY_PROFILE" \
  --wait --output-format json | jq -e '.status == "Accepted"'
codesign --verify --strict --check-notarization "$work/rustsearch"
mkdir -p target/signed/release
install -m 755 "$work/rustsearch" target/signed/release/rustsearch
