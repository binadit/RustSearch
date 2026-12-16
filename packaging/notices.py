#!/usr/bin/env python3
"""Build a combined release notice for all normal dependency trees (stdout)."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


HERE = Path(__file__).resolve().parent
TARGETS = (
    "x86_64-apple-darwin", "aarch64-apple-darwin",
    "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl",
)
# These upstream workspace files are missing from the crates.io archives.
# https://github.com/apache/datasketches-rust/tree/fdb38b85d22e6549ab283bf3b9b133659267d19f
# htmlescape 0.3.1 offers Apache-2.0 / MIT / MPL-2.0 without a license file.
# Select Apache-2.0 and ship https://www.apache.org/licenses/LICENSE-2.0.txt.
SUPPLEMENTS = {
    "datasketches-0.2.0": {
        "LICENSE": "2a93522cc3e0d15510a70e0e7aaf33dc6a1588c39ca4a5c60c4b0121ed25eaf4",
        "NOTICE": "624b424b930d7ce49f8856323c6aa5ffbcaa71a474d60bf8f60852f8aa20bcfa",
    },
    "htmlescape-0.3.1": {
        "LICENSE-APACHE": "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
    },
}
# Derived algorithms and tables have additional attribution inside the crate.
# Review the path and text again when changing the locked package version.
DERIVED = {
    "rust-stemmers": ("1.2.0", "algorithms/LICENSE",
                      "ea2879fe94b4b2e6b3c6fb18b3bf265f9ff162637e5e1ac21fabc43d8cf34961"),
    "regex-syntax": ("0.8.12", "src/unicode_tables/LICENSE-UNICODE",
                     "74db5baf44a41b1000312c673544b3374e4198af5605c7f9080a402cec42cfa3"),
    "unicode-ident": ("1.0.27", "LICENSE-UNICODE",
                      "f7db81051789b729fea528a63ec4c938fdcb93d9d61d97dc8cc2e9df6d47f2a1"),
}
# Exact root LICENSE at both upstream revisions used by the subcrates.
TANTIVY_REVISIONS = {
    "c6e77d27c605cb3cea1a933fa7d68632aeb7865e",
    "9e63fc508153ef770f9ff980c8fa2f11e8e2e6db",
}
TANTIVY_LICENSE = "acacd14bebbffdb30d62443c282fb4da3e81915a9f69c63d5d745a029f44de8a"
TERMS = re.compile(r"^(?:.+[-_.])?(?:licen[cs]e|unlicen[cs]e|copying)(?:[._-]|$)", re.I)
OTHER = re.compile(r"^(?:.+[-_.])?(?:notice|authors|copyright|patents)(?:[._-]|$)", re.I)


def cargo(*args):
    return subprocess.check_output(["cargo", *args], cwd=HERE.parent, encoding="utf-8")


def packages():
    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1"))
    by_label = {}
    for package in metadata["packages"]:
        label = (package["name"], "v" + package["version"])
        by_label.setdefault(label, []).append(package)
    required = set()
    for target in TARGETS:
        tree = cargo("tree", "--locked", "-p", "rustsearch-server", "--target", target,
                     "--edges", "normal", "--prefix", "none", "--format", "{p}")
        for line in tree.splitlines():
            required.add(tuple(line.split()[:2]))
    if not required:
        raise ValueError("empty dependency tree")
    for label in sorted(required):
        matches = by_label.get(label, [])
        if len(matches) != 1:
            raise ValueError(f"unknown or ambiguous dependency: {label}")
        package = matches[0]
        if package["id"] not in metadata["workspace_members"]:
            yield package


def read_text(path, digest=None):
    data = path.read_bytes()
    if not data.strip() or (digest and hashlib.sha256(data).hexdigest() != digest):
        raise ValueError(f"missing or changed notice: {path.name}")
    return data.decode("utf-8")


def files_for(package, tantivy_root):
    root = Path(package["manifest_path"]).parent
    label = package["name"] + "-" + package["version"]
    declared = package["license_file"]
    files = {}
    found = False
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root).as_posix()
        if path.is_file() and (name == declared or TERMS.match(path.name) or OTHER.match(path.name)):
            files[name] = read_text(path)
            if name == declared or (path.parent == root and TERMS.match(path.name)):
                found = True
    if declared and declared not in files:
        raise ValueError(f"absent declared license for {label}")
    if package["name"] in DERIVED:
        version, name, digest = DERIVED[package["name"]]
        if (version != package["version"] or name not in files
                or hashlib.sha256(files[name].encode("utf-8")).hexdigest() != digest):
            raise ValueError(f"review derived notice {name} for {label}")
    if label in SUPPLEMENTS:
        for name, digest in SUPPLEMENTS[label].items():
            files["upstream/" + name] = read_text(HERE / label / name, digest)
    elif not found:
        if (tantivy_root and package["repository"] == "https://github.com/quickwit-oss/tantivy"
                and package["license"] == "MIT"
                and json.loads(read_text(root / ".cargo_vcs_info.json"))["git"]["sha1"]
                in TANTIVY_REVISIONS):
            files["upstream/LICENSE"] = read_text(tantivy_root / "LICENSE", TANTIVY_LICENSE)
        else:
            raise ValueError(f"missing license for {label}, review upstream source")
    return files


def generate():
    crates = list(packages())
    tantivy_root = next((Path(p["manifest_path"]).parent for p in crates
                         if p["name"] == "tantivy"), None)
    if not crates:
        raise ValueError("no third-party dependencies found")
    lines = ["RustSearch third-party notices", "", "Combined normal dependencies for:",
             *TARGETS, "", f"Packages: {len(crates)}", ""]
    # Reference each verbatim text once even when many packages share it.
    texts = {}
    for package in crates:
        lines.append(f'{package["name"]} {package["version"]} ({package["license"] or "see file"})')
        if package["repository"]:
            lines.append(package["repository"])
        if package["name"] == "htmlescape" and package["version"] == "0.3.1":
            lines.append("Selected Apache-2.0 option. Authors: " + ", ".join(package["authors"]))
        for name, text in files_for(package, tantivy_root).items():
            identifier = texts.setdefault(text, len(texts) + 1)
            lines.append(f"  {name} -> [{identifier}]")
        lines.append("")
    for text, identifier in texts.items():
        lines.extend([f"=== [{identifier}] ===", text, ""])
    return "\n".join(lines)


if __name__ == "__main__":
    try:
        sys.stdout.buffer.write(generate().encode("utf-8"))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"notice generation failed: {error}")
