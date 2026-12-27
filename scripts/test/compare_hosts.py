"""Paired Windows benchmark, CPU-only by default. With --hardware the synthetic picture uses the GPU.

python scripts/test/compare_hosts.py --before OLD.exe --after NEW.exe --csv build/results.csv
"""
import argparse
import csv
import io
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import tempfile
import time

import winproc as win

METRICS = "frames first_ms encode_ms net_ms total_ms p95_ms p99_ms gap_max_ms fps mbps lost keys".split()


def sample(args, exe, case, folder):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    key = folder / "test.key"
    env = {**os.environ, "LOCALAPPDATA": str(folder), "USERPROFILE": str(folder), "APPDATA": str(folder)}
    cmd = [exe, "--bind", "127.0.0.1", "--view-only", "--no-window", "--port", str(port), "--config", str(key)]
    if args.hardware:
        cmd.append("--test-pattern" if case == "simple-h264" else "--busy")
    else:
        cmd.extend(["--test-pattern", "--software"])
    host = win.Process(cmd, env, None, win.NEW_GROUP)
    try:
        while not key.exists() or port not in win.udp_port(host.pid):
            if not host.running() or time.monotonic() - host.born > 10:
                raise RuntimeError("Test host did not start")
            time.sleep(0.02)
        client = [args.client, "--sample-port", str(port), "--key-file", str(key),
                  "--only", case, "--secs", str(args.secs), "--width", str(args.width),
                  "--kbps", str(args.kbps)]
        result = subprocess.run(client, capture_output=True, text=True, timeout=args.secs + 12)
        if not result.returncode:
            row, = csv.DictReader(io.StringIO(result.stdout))
            if list(row) != METRICS:
                raise RuntimeError("Unexpected benchmark results")
            row["status"] = "ok"
        else:
            # Do not suppress host errors or keep testing the GPU after a failure.
            reasons = ("no first frame during the measurement", "no video during the measurement")
            failure = next((s for s in reasons if s in result.stderr), None)
            if args.hardware or not failure:
                raise RuntimeError(failure or f"Benchmark client failed with exit code {result.returncode}")
            row = dict.fromkeys(METRICS, "")
            row.update(status=failure, frames=0)
        time.sleep(.25)
    finally:
        if not host.running() or not win.ctrl(host.pid) or not host.wait(6) or host.code() != 0:
            host.kill()
            raise RuntimeError("Test host did not exit cleanly. Stop testing.")
    log, = (folder / "PC Remote" / "logs").glob("*.log")
    text = log.read_text(encoding="utf-8", errors="replace")
    # The temporary log goes away immediately. Preserve only a fixed failure
    # category, never arbitrary log text or the test key.
    for marker in ("took the graphics device away", "Still closing", "Stopped:", "was interrupted"):
        if marker in text:
            raise RuntimeError(f"Test host reported '{marker}'. Stop testing.")
    if "Ended clean" not in text:
        raise RuntimeError("Missing clean shutdown marker. Stop testing.")
    if ("Opened the software encoder" in text) == args.hardware:
        raise RuntimeError("Unexpected encoder. Stop testing.")
    return row


def run(args):
    job = win.Job()  # also stops children if the benchmark itself exits
    failed = False
    cases = args.only or ["simple-h264", "wifi-2%loss", "vpn-12mbit"]
    with open(args.csv, "x", newline="") as f:
        writer = None
        for case in cases:
            if not args.hardware and case.startswith("busy-"):
                raise ValueError("The CPU test uses its own scrolling picture. Use simple-h264.")
            samples = {"before": [], "after": []}
            for n in range(args.rounds):
                order = ("after", "before") if n % 2 else ("before", "after")
                for side in order:
                    with tempfile.TemporaryDirectory(prefix="pcr-bench-") as folder:
                        row = sample(args, getattr(args, side), case, Path(folder))
                    samples[side].append(row)
                    record = dict(mode="hardware" if args.hardware else "software", case=case,
                                  round=n+1, build=side, seconds=args.secs, width_limit=args.width,
                                  kbps_limit=args.kbps, **row)
                    if writer is None:
                        writer = csv.DictWriter(f, fieldnames=record)
                        writer.writeheader()
                    writer.writerow(record)
                    f.flush()
                    if row["status"] != "ok":
                        failed = True
                        print(case, n+1, side, row["status"], flush=True)
                    else:
                        print(case, n+1, side, row["frames"], "frames, median", row["total_ms"],
                              "ms, p95", row["p95_ms"], "ms", flush=True)
            if any(r["status"] != "ok" for rows in samples.values() for r in rows):
                print("Incomplete pairs. See individual outcomes in the CSV.")
                continue
            print("Median of rounds         before      after")
            for metric in METRICS:
                b, a = [statistics.median(float(r[metric]) for r in rows) for rows in samples.values()]
                print(f"{metric:20} {b:10.3f} {a:10.3f}")
    if failed:
        sys.exit("One or more samples did not deliver video")
    return job


if __name__ == "__main__":
    # Separate, hidden console: Ctrl+Break is sent only to the test host's own process group.
    if not os.environ.get("PCR_COMPARE_CHILD"):
        sys.exit(subprocess.call([sys.executable, "-u", *sys.argv], creationflags=win.NO_WINDOW,
                                 env={**os.environ, "PCR_COMPARE_CHILD": "1"},
                                 stdin=subprocess.DEVNULL, stdout=sys.stdout, stderr=sys.stderr))
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--before", required=True, type=os.path.abspath)
    p.add_argument("--after", required=True, type=os.path.abspath)
    p.add_argument("--client", default="target/release/bench.exe", type=os.path.abspath)
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--secs", type=float, default=4)
    p.add_argument("--width", type=int, default=0)
    p.add_argument("--kbps", type=int, default=0)
    p.add_argument("--only", choices=["simple-h264", "busy-h264", "busy-h265", "wifi-2%loss", "vpn-12mbit",
                                          "city-direct", "city-relay"], action="append")
    p.add_argument("--csv", required=True)
    p.add_argument("--hardware", action="store_true", help="Use the graphics chip for both builds")
    args = p.parse_args()
    if not args.rounds > 0 or not 1 <= args.secs <= 3600:
        p.error("Use positive rounds and 1 to 3600 seconds")
    if not 0 <= args.width <= 65535 or not 0 <= args.kbps <= 4294967295:
        p.error("Invalid width or bitrate limit")
    run(args)
