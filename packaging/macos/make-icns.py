#!/usr/bin/env python3
"""Build Kinora.icns from packaging/common/app-icon.svg (needs rsvg-convert). Pure Python, no iconutil."""
import struct, subprocess, sys, pathlib

here = pathlib.Path(__file__).resolve().parent
svg = here.parent / "common" / "app-icon.svg"
out = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else here / "Kinora.icns"
# (icns type, pixel size): PNG-compressed entries understood by macOS 10.7+.
entries = [("icp4", 16), ("icp5", 32), ("icp6", 64), ("ic07", 128), ("ic08", 256), ("ic09", 512),
           ("ic10", 1024), ("ic11", 32), ("ic12", 64), ("ic13", 256), ("ic14", 512)]
body = b""
for kind, px in entries:
    png = subprocess.check_output(["rsvg-convert", "-w", str(px), "-h", str(px), str(svg)])
    body += kind.encode() + struct.pack(">I", len(png) + 8) + png
out.write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)
print(f"wrote {out} ({out.stat().st_size} bytes)")
