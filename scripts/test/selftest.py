"""Tests e2e.py itself against a stand-in for the host: without a fault everything must pass, and each fault
must make the right check fail. Touches no graphics and needs no host. About two minutes.

  cargo build --release -p mockhost --example e2e_client --example e2e_standin
  python scripts/test/selftest.py FOLDER_WITH_BOTH_EXES
"""
import concurrent.futures
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
SYSTEM = pathlib.Path(os.environ["SystemRoot"]) / "System32"
# Fault, the check that must fail, and options that keep it short. PCR_DRIVER is a DLL to load.
SHORT = ["--starts", "3", "--connections", "12"]
FAULTS = [
    ("driver", 2, []), ("direct3d", 2, []), ("sly", 1, []), ("stall", 1, []), ("one-session", 1, []), ("hang", 3, []), ("slow-end", 3, []),
    ("code", 3, []), ("child", 3, []), ("leak-handles", 4, SHORT), ("leak-memory", 4, SHORT), ("leak-threads", 4, SHORT), ("leak-gdi", 4, SHORT),
    ("leak-user", 4, SHORT), ("second", 5, []), ("not-clean", 6, []), ("no-log", 6, []), ("key-in-log", 6, []), ("code-in-log", 6, []), ("busy", 7, []),
]


def run(folder, fault, extra, driver=None):
    clip = HERE.parents[1] / "ios" / "Tests" / "Fixtures" / "pattern_h264.pcrv"
    env = {**os.environ, "PCR_CLIP": str(clip), "PCR_FAULT": fault}
    if driver:
        env["PCR_DRIVER"] = str(driver)
    args = [sys.executable, str(HERE / "e2e.py"), "--host", str(folder / "e2e_standin.exe"), "--client", str(folder / "e2e_client.exe"), *extra]
    r = subprocess.run(args, env=env, capture_output=True, text=True, timeout=300)
    results = {int(n): x for n, x in re.findall(r"^(\d)\. .*? (pass|FAIL|not run) +[\d.]+(?:  |$)", r.stdout, re.M)}
    return r.returncode, results, r.stdout + r.stderr


def main():
    folder = pathlib.Path(sys.argv[1]).resolve()
    bad = 0

    def report(name, good, took, text):
        nonlocal bad
        bad += not good
        print(f"{'ok  ' if good else 'FAIL'}  {name}  ({took:.0f} s)", flush=True)
        if not good:
            print(text)

    start = time.monotonic()
    code, results, text = run(folder, "", [])
    report("a host without faults passes everything", code == 0 and set(results.values()) == {"pass"} and len(results) == 7, time.monotonic() - start, text)
    start = time.monotonic()
    code, results, text = run(folder, "no-window", ["--only", "3,5"])
    report("a host that does not know --window is not called fine", code == 2 and "FAIL" not in results.values(), time.monotonic() - start, text)

    with tempfile.TemporaryDirectory() as tmp:
        # Harmless DLLs; only the name, or what it stands for, matters.
        fake = pathlib.Path(tmp) / "igd10iumd64.dll"
        shutil.copy(SYSTEM / "version.dll", fake)
        dlls = {"driver": fake, "sly": fake, "direct3d": SYSTEM / "d3d10warp.dll"}

        def one(x):
            fault, number, extra = x
            start = time.monotonic()
            code, results, text = run(folder, fault, ["--only", str(number), *extra], dlls.get(fault))
            # Check 2 always runs, and it also ends hosts.
            others = [n for n, r in results.items() if r == "FAIL" and n not in (2, number)]
            return f"{fault}: check {number} fails", code == 1 and results.get(number) == "FAIL" and not others, time.monotonic() - start, text

        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            for r in pool.map(one, FAULTS):
                report(*r)
    print("problems:", bad)
    sys.exit(bad > 0)


if __name__ == "__main__":
    main()
