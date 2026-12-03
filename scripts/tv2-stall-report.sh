#!/bin/bash
# usage: tv2-stall-report.sh <guest.log> [throttled-at.txt]
# Start time (join to first picture), quality switches and video stalls. With the file written by
# tv2-throttled-run.sh (UTC time the link was throttled) the times are relative to the collapse
# and the longest stall after the last switch that followed it is reported.
L=$1; T=${2:-}
python3 - "$L" "$T" <<'PY'
import re, sys
from datetime import datetime
log, thr = sys.argv[1], sys.argv[2]
def ts(line):
    m = re.match(r'(\d{4}-\d\d-\d\dT)?(\d\d):(\d\d):(\d\d\.\d+)', line)
    return int(m[2]) * 3600 + int(m[3]) * 60 + float(m[4]) if m else None
lines = open(log, errors='replace').read().splitlines()
joined = next((ts(l) for l in lines if 'joined a watch together room' in l), None)
first = next((ts(l) for l in lines if 'first video frame ready' in l), None)
if joined is not None and first is not None:
    print(f"join -> first picture: {first - joined:.1f} s")
else:
    print("join -> first picture: never (no video frame)")
playing = next((ts(l) for l in lines if 'started on a quality tier' in l or 'media opened' in l), None)
collapse = None
if thr:
    try:
        h, m, s = open(thr).read().strip().split(':'); collapse = int(h) * 3600 + int(m) * 60 + float(s)
    except Exception:
        pass
rel = (lambda t: t - collapse) if collapse is not None else (lambda t: t - (playing or 0))
unit = 'after the collapse' if collapse is not None else 'after the open'
switches = [(rel(ts(l)), re.search(r'tier=(\w+)', l)[1]) for l in lines if 'quality switched' in l]
stalls = [(rel(ts(l)), int(re.search(r'gap_ms=(\d+)', l)[1])) for l in lines if 'video stall' in l]
print("switches:", ", ".join(f"{t:+.1f}s -> {tier}" for t, tier in switches) or "none")
print("stalls (> 500 ms):", ", ".join(f"{t:+.1f}s {ms} ms" for t, ms in stalls) or "none", f"({unit})")
after = [s for s in switches if collapse is None or s[0] >= 0]
if after:
    last = after[-1][0]
    late = [ms for t, ms in stalls if t >= last]
    print(f"after the last switch ({last:+.1f}s): {len(late)} stalls, longest {max(late) if late else 0} ms")
voice = [l for l in lines if 'voice continuity' in l]
if voice:
    last = voice[-1]
    gap = max(int(re.search(r'longest_gap_ms=(\d+)', l)[1]) for l in voice)
    print(f"voice at the guest: longest gap between packets {gap} ms, " + ' '.join(re.findall(r'(packets=\d+|concealed_frames=\d+)', last)))
else:
    print("voice at the guest: no continuity log (needs a debug-assertions build and a live mic)")
total = sum(ms for t, ms in stalls if collapse is None or t >= 0)
print(f"total stalled time {unit}: {total} ms")
PY
