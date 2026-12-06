#!/usr/bin/env python3
"""Convert the Kinora Line SVG icons (docs/design/icons) to Android vector drawables.

Handles the elements the icon set uses: path, rect (rx), circle, ellipse, line, polyline, polygon.
Usage: svg2vd.py <icons dir> <res/drawable dir>
"""
import re, sys, pathlib
import xml.etree.ElementTree as ET

NS = "{http://www.w3.org/2000/svg}"

def f(v):
    return ("%.3f" % v).rstrip("0").rstrip(".")

def rect_path(a):
    x, y, w, h = (float(a.get(k, 0)) for k in ("x", "y", "width", "height"))
    rx = float(a.get("rx", a.get("ry", 0)) or 0)
    ry = float(a.get("ry", a.get("rx", 0)) or 0)
    if rx == 0 and ry == 0:
        return f"M{f(x)} {f(y)}h{f(w)}v{f(h)}h{f(-w)}Z"
    return (f"M{f(x+rx)} {f(y)}h{f(w-2*rx)}a{f(rx)} {f(ry)} 0 0 1 {f(rx)} {f(ry)}v{f(h-2*ry)}"
            f"a{f(rx)} {f(ry)} 0 0 1 {f(-rx)} {f(ry)}h{f(-(w-2*rx))}a{f(rx)} {f(ry)} 0 0 1 {f(-rx)} {f(-ry)}"
            f"v{f(-(h-2*ry))}a{f(rx)} {f(ry)} 0 0 1 {f(rx)} {f(-ry)}Z")

def ellipse_path(cx, cy, rx, ry):
    return (f"M{f(cx-rx)} {f(cy)}a{f(rx)} {f(ry)} 0 1 0 {f(2*rx)} 0a{f(rx)} {f(ry)} 0 1 0 {f(-2*rx)} 0Z")

def points(s):
    n = [float(v) for v in re.split(r"[ ,]+", s.strip()) if v]
    return list(zip(n[0::2], n[1::2]))

def convert(svg_path):
    root = ET.parse(svg_path).getroot()
    vb = root.get("viewBox", "0 0 24 24").split()
    sw = root.get("stroke-width", "1.75")
    cap = root.get("stroke-linecap", "round")
    join = root.get("stroke-linejoin", "round")
    paths = []
    for el in root.iter():
        tag = el.tag.replace(NS, "")
        a = el.attrib
        d = None
        if tag == "path":
            d = a["d"]
        elif tag == "rect":
            d = rect_path(a)
        elif tag == "circle":
            r = float(a["r"]); d = ellipse_path(float(a["cx"]), float(a["cy"]), r, r)
        elif tag == "ellipse":
            d = ellipse_path(float(a["cx"]), float(a["cy"]), float(a["rx"]), float(a["ry"]))
        elif tag == "line":
            d = f"M{a['x1']} {a['y1']}L{a['x2']} {a['y2']}"
        elif tag in ("polyline", "polygon"):
            p = points(a["points"])
            d = "M" + "L".join(f"{f(x)} {f(y)}" for x, y in p) + ("Z" if tag == "polygon" else "")
        if d is None:
            continue
        fill = a.get("fill", root.get("fill", "none"))
        stroke = a.get("stroke", root.get("stroke", "currentColor"))
        attrs = [f'android:pathData="{d}"']
        if fill != "none":
            attrs.append('android:fillColor="#FFFFFFFF"')
        if stroke != "none":
            attrs.append('android:strokeColor="#FFFFFFFF"')
            attrs.append(f'android:strokeWidth="{a.get("stroke-width", sw)}"')
            attrs.append(f'android:strokeLineCap="{cap}"')
            attrs.append(f'android:strokeLineJoin="{join}"')
        paths.append("    <path\n        " + "\n        ".join(attrs) + "/>")
    w, h = vb[2], vb[3]
    return (f'<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
            f'    android:width="24dp"\n    android:height="24dp"\n'
            f'    android:viewportWidth="{w}"\n    android:viewportHeight="{h}">\n'
            + "\n".join(paths) + "\n</vector>\n")

def main():
    src, dst = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    dst.mkdir(parents=True, exist_ok=True)
    for svg in sorted(src.glob("*.svg")):
        name = "ic_" + svg.stem.replace("-", "_")
        (dst / f"{name}.xml").write_text(convert(svg))
    print("converted", len(list(dst.glob("ic_*.xml"))), "icons")

main()
