#!/usr/bin/env python3
"""Generate a third-party notice for Kinora's Rust dependencies.

Walks `cargo metadata` for the packages that are actually compiled into the
`kinora` binary for the host target, and writes name, version, license
expression, source URL and the full license/notice files shipped in each crate.
This is the project's documented alternative to `cargo about`.

Usage: gen-rust-notices.py <output-file> [--target <triple>]
"""
import json, os, subprocess, sys

LICENSE_NAMES = ("license", "licence", "copying", "notice", "unlicense")

def main():
    args = sys.argv[1:]
    if not args:
        sys.exit(__doc__)
    out = args[0]
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if "--target" in args:
        cmd += ["--filter-platform", args[args.index("--target") + 1]]
    meta = json.loads(subprocess.check_output(cmd))
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = next(p["id"] for p in meta["packages"] if p["name"] == "kinora")
    # Reachable set over normal (non-dev, non-build-only) dependencies, plus build deps
    # are excluded because they are not linked into the shipped binary.
    seen, stack = set(), [root]
    while stack:
        i = stack.pop()
        if i in seen:
            continue
        seen.add(i)
        for dep in nodes[i]["deps"]:
            if any(k["kind"] in (None, "normal") for k in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    chosen = sorted((pkgs[i] for i in seen if not pkgs[i]["source"] is None),
                    key=lambda p: (p["name"], p["version"]))
    with open(out, "w", encoding="utf-8") as f:
        f.write("Kinora - third-party Rust crates\n")
        f.write("=" * 32 + "\n\n")
        f.write(f"{len(chosen)} crates are linked into the kinora executable. Each is listed with its\n")
        f.write("license expression and the license/notice files distributed with the crate.\n\n")
        for p in chosen:
            f.write("-" * 72 + "\n")
            f.write(f"{p['name']} {p['version']}\n")
            f.write(f"License: {p['license'] or 'see license file'}\n")
            if p.get("repository"):
                f.write(f"Source: {p['repository']}\n")
            f.write("\n")
            d = os.path.dirname(p["manifest_path"])
            files = sorted(n for n in os.listdir(d)
                           if os.path.isfile(os.path.join(d, n))
                           and n.lower().startswith(LICENSE_NAMES))
            for n in files:
                with open(os.path.join(d, n), encoding="utf-8", errors="replace") as lf:
                    f.write(f"[{n}]\n{lf.read().strip()}\n\n")
    print(f"wrote {out} ({len(chosen)} crates)")

main()
