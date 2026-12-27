#!/usr/bin/env python3
"""Compares the BENCH lines in bench-N-before.log and bench-N-after.log."""
import glob
import os
import re
import statistics
import sys

LINE = re.compile(r"BENCH name=(\S+) value=([0-9.eE+-]+) unit=(\S+)")
runs = {}
for path in sorted(glob.glob(os.path.join(sys.argv[1], "bench-[0-9]*-*.log"))):
    side = path.rsplit("-", 1)[1][:-4]
    with open(path, encoding="utf-8", errors="replace") as f:
        for name, value, unit in LINE.findall(f.read()):
            runs.setdefault((name, unit), {}).setdefault(side, []).append(float(value))
if not runs:
    sys.exit("no BENCH lines found")
print(f"{'':<34}{'before':>12}{'after':>12}{'change':>9}  spread before / after")
for (name, unit), sides in runs.items():
    if set(sides) != {"before", "after"}:
        print(f"{name + ', ' + unit:<34} only measured for {', '.join(sides)}")
        continue
    b, a = (statistics.median(sides[s]) for s in ("before", "after"))
    spread = " / ".join(f"{min(sides[s]):.4g}-{max(sides[s]):.4g}" for s in ("before", "after"))
    change = f"{(a / b - 1) * 100:+.0f} %" if b else "-"
    print(f"{name + ', ' + unit:<34}{b:>12.4g}{a:>12.4g}{change:>9}  {spread}")
