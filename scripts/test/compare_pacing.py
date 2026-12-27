"""Compare the CSV rows from two runs of crates/proto/src/server/tests/rate_bench.rs.

python scripts/test/compare_pacing.py --before build/compare-build3/rate-before.csv --after build/compare-build3/rate-after.csv

Use the same simulation, frame rate and duration for both runs. Save only the CSV
header and data lines from cargo test --locked --release -p proto --lib rate_bench
-- --ignored --nocapture. These are simulated network delays, without encoding,
retransmissions, decoding or presentation on a phone.
"""
import argparse
import csv
import math
from pathlib import Path


TIMES = ("median_ms", "p95_ms", "p99_ms")
RATES = ("offered_video_mbps", "complete_video_mbps")
COUNTS = ("kbps", "dropped_packets", "sent_packets", "incomplete_frames")


def read(path, frames):
    cases = {}
    with path.open(encoding="utf-8-sig", newline="") as stream:
        rows = csv.DictReader(stream, strict=True)
        fields = rows.fieldnames or []
        required = {"case", *COUNTS, *TIMES, *RATES}
        if len(fields) != len(set(fields)) or not required.issubset(fields):
            raise ValueError(f"{path} has missing or duplicate simulation columns")
        for row in rows:
            where = f"{path} line {rows.line_num}"
            if None in row or None in row.values():
                raise ValueError(f"{where} has the wrong number of columns")
            name = row["case"].strip()
            if not name or name in cases:
                raise ValueError(f"{where} has an empty or duplicate case name")
            for field in (*COUNTS, *TIMES, *RATES):
                try:
                    value = int(row[field]) if field in COUNTS else float(row[field])
                except ValueError:
                    raise ValueError(f"{where} has an invalid {field}") from None
                valid = 0 <= value < 2**64 if field in COUNTS else 0 <= value < math.inf
                if not valid:
                    raise ValueError(f"{where} has an out-of-range {field}")
                row[field] = value
            if not row["kbps"] or not row["sent_packets"] or row["dropped_packets"] > row["sent_packets"]:
                raise ValueError(f"{where} has invalid capacity or packet counts")
            if row["incomplete_frames"] >= frames:
                raise ValueError(f"{where} has no complete frames to measure or the wrong frame count")
            if not row["median_ms"] <= row["p95_ms"] <= row["p99_ms"]:
                raise ValueError(f"{where} has out-of-order latency percentiles")
            if row["complete_video_mbps"] > row["offered_video_mbps"]:
                raise ValueError(f"{where} delivered more video than offered")
            cases[name] = row
    if not cases:
        raise ValueError(f"{path} has no scenarios")
    return cases


def ratio(x, y):
    return f"{x / y:.3f}x" if x > 0 and y > 0 else "n/a"


def compare(before, after, fps, seconds):
    frames = fps * seconds
    old, new = read(before, frames), read(after, frames)
    if old.keys() != new.keys():
        raise ValueError(f"Unpaired scenarios: {', '.join(sorted(old.keys() ^ new.keys()))}")
    for name, a in old.items():
        if a["kbps"] != new[name]["kbps"]:
            raise ValueError(f"Link capacity changed for {name}")

    print(f"Virtual network only, {fps} fps for {seconds} s. Before -> after.")
    print("Latency includes only complete frames. Ratios divide old by new latency or loss rate.")
    print("Packet drops use all forward packets sent in that run. pp = percentage points.")
    for name, a in old.items():
        b = new[name]
        print(f"\n{name}  {a['kbps'] / 1000:g} Mbit/s")
        for key in TIMES:
            x, y = a[key], b[key]
            print(f"  {key[:-3]:20} {x:.3f} -> {y:.3f} ms  ({y - x:+.3f} ms, {ratio(x, y)})")
        for label, key, n, m in (
            ("Incomplete frames", "incomplete_frames", frames, frames),
            ("Dropped packets", "dropped_packets", a["sent_packets"], b["sent_packets"]),
        ):
            x, y = 100 * a[key] / n, 100 * b[key] / m
            print(f"  {label:20} {a[key]}/{n} ({x:.3f}%) -> {b[key]}/{m} ({y:.3f}%)"
                  f"  ({y - x:+.3f} pp, {ratio(x, y)})")
        for label, key in zip(("Offered video", "Complete video"), RATES):
            x, y = a[key], b[key]
            print(f"  {label:20} {x:.3f} -> {y:.3f} Mbit/s  ({y - x:+.3f} Mbit/s)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--before", required=True, type=Path)
    parser.add_argument("--after", required=True, type=Path)
    parser.add_argument("--fps", type=int, default=60, help="FPS from rate_bench.rs (default 60)")
    parser.add_argument("--seconds", type=int, default=20, help="SECONDS from rate_bench.rs (default 20)")
    args = parser.parse_args()
    if args.fps < 1 or args.seconds < 1:
        parser.error("Frame rate and duration must be positive")
    try:
        compare(args.before, args.after, args.fps, args.seconds)
    except (OSError, ValueError, csv.Error) as e:
        parser.error(str(e))
