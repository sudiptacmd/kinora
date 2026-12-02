#!/usr/bin/env bash
# Bumps the workspace version, refreshes Cargo.lock and dates the CHANGELOG for a release.
# Usage: cut-release.sh X.Y.Z[-pre]   (run from the repository root; edits files in place)
set -euo pipefail
version="${1:?usage: cut-release.sh X.Y.Z[-pre]}"
today="${RELEASE_DATE:-$(date -u +%F)}"

if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "invalid version '$version' (expected X.Y.Z or X.Y.Z-pre)" >&2; exit 1
fi

# 1. Workspace version (the kinora crate inherits it via version.workspace = true).
python3 - "$version" <<'PY'
import re, sys
v = sys.argv[1]
s = open("Cargo.toml", encoding="utf-8").read()
m = re.search(r"(?ms)^\[workspace\.package\]\n.*?(?=^\[|\Z)", s)
if not m: sys.exit("no [workspace.package] in Cargo.toml")
sec, n = re.subn(r'(?m)^version\s*=\s*"[^"]*"', f'version = "{v}"', m.group(0), count=1)
if n != 1: sys.exit("no version key in [workspace.package]")
open("Cargo.toml", "w", encoding="utf-8").write(s[:m.start()] + sec + s[m.end():])
PY

# 2. Cargo.lock: only the workspace members' own versions change; nothing is fetched or built.
cargo update -w --offline 2>/dev/null || cargo update -w || cargo metadata --format-version 1 >/dev/null

# 3. CHANGELOG.
python3 - "$version" "$today" <<'PY'
import re, sys
v, today = sys.argv[1:3]
s = open("CHANGELOG.md", encoding="utf-8").read()
if re.search(rf"(?m)^## \[{re.escape(v)}\] - \d{{4}}-\d{{2}}-\d{{2}}[ \t]*$", s):
    sys.exit(f"CHANGELOG already has a dated {v} section")
pending = re.search(rf"(?m)^## \[{re.escape(v)}\] - Unreleased[ \t]*$", s)
if pending:
    # The release heading was prepared in advance: just date it.
    s = s[:pending.start()] + f"## [{v}] - {today}" + s[pending.end():]
else:
    m = re.search(r"(?m)^## \[Unreleased\][^\n]*$", s)
    if not m: sys.exit("no '## [Unreleased]' heading in CHANGELOG.md")
    s = s[:m.start()] + f"## [Unreleased]\n\n## [{v}] - {today}" + s[m.end():]
# Link references at the bottom.
repo = "https://github.com/sudiptacmd/kinora"
if re.search(rf"(?m)^\[{re.escape(v)}\]:", s) is None:
    prev = re.findall(r"(?m)^\[(\d[^\]]*)\]:", s)
    link = (f"[{v}]: {repo}/compare/v{prev[0]}...v{v}" if prev else f"[{v}]: {repo}/releases/tag/v{v}")
    s = re.sub(r"(?m)^(\[Unreleased\]:[^\n]*\n)", lambda mm: mm.group(1) + link + "\n", s, count=1) \
        if re.search(r"(?m)^\[Unreleased\]:", s) else s.rstrip("\n") + "\n" + link + "\n"
s = re.sub(r"(?m)^\[Unreleased\]:.*$", f"[Unreleased]: {repo}/compare/v{v}...HEAD", s, count=1)
open("CHANGELOG.md", "w", encoding="utf-8").write(s)
PY
