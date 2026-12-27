"""Tests the whole PC program: that it starts, streams, recovers and ends cleanly. About a minute.

  cargo build --release -p pc-remote-host --bin pc-remote-host
  cargo build --release -p mockhost --example e2e_client
  python scripts/test/e2e.py --host pc-remote-host.exe --client e2e_client.exe

The host always runs with --test-pattern --software, so it must never touch the graphics chip. The first
check makes sure of that before anything else runs, and ends the host before a graphics driver gets to do
anything. Nothing appears on screen: the windows are on a desktop of their own. The user's own Stripes
is left alone: other port, other key, other folders. The pairing key is never printed.

  --only 2,4        only these checks (2 always runs)
  --soak MINUTES    also stream for that long
  --starts N, --connections N    longer loops for check 4 (10 and 12)
  --logs FOLDER     keep the hosts' logs there, except any that contain the key

Exit code: 0 all passed, 1 something failed, 2 nothing failed but something could not be run.
"""
import argparse
import base64
import json
import os
import pathlib
import random
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

import winproc as win

END_LIMIT = 2.0  # Seconds the host may take to end.
WM_CLOSE, WM_COMMAND, OK_BUTTON = 0x10, 0x111, 1
CHECKS = {}


class Stop(Exception):
    """This check cannot go on."""


class Driver(Exception):
    """The host has touched the graphics chip: nothing more may be started."""


def check(number, name, limit):
    def add(f):
        CHECKS[number] = (name, limit, f)
        return f

    return add


def say(text=""):
    """The only way out: hides whatever could be a pairing key or code."""
    text = re.sub(r"PCR1:\S*|[0-9A-Fa-f]{40,}", "[hidden]", str(text))
    print(re.sub(r"[^\n\x20-\x7e]", "?", text), flush=True)


class Run:
    def __init__(self, a):
        self.exe, self.client, self.a = a.host, a.client, a
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="pcr-e2e-"))
        self.env = {**os.environ, "LOCALAPPDATA": str(self.tmp / "local"), "USERPROFILE": str(self.tmp / "home"), "APPDATA": str(self.tmp / "roaming")}
        for folder in ("local", "home", "roaming"):
            (self.tmp / folder).mkdir()
        self.job, self.desk = win.Job(), win.Desktop()
        self.hosts, self.clients, self.driver = [], [], None
        self.window = True  # Until the host says that it does not know --window.
        self.problems, self.notes, self.missing, self.deadline = [], [], [], 0
        self.logs, self.log_problems = 0, []
        self.table = {}

    # Results

    def ok(self, what, good, more="", quiet=False):
        if not good:
            self.problems.append(what)
        if not good or not quiet:
            say(f"  {'ok  ' if good else 'FAIL'}  {what}" + (f"  ({more})" if more != "" else ""))
        return bool(good)

    def must(self, what, good, more="", quiet=False):
        if not self.ok(what, good, more, quiet):
            raise Stop

    def until(self, f, seconds, every=.02):
        """What f gives as soon as that is something, or what it gave last."""
        end = min(time.monotonic() + seconds, self.deadline)
        while True:
            if self.driver:
                raise Driver
            r = f()
            if r or time.monotonic() > end:
                return r
            time.sleep(every)

    # Programs

    def port(self):
        while True:
            port = random.randint(48100, 48990)
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
                try:
                    s.bind(("127.0.0.1", port))
                    return port
                except OSError:
                    pass

    def look(self):
        """Runs all the time: notes the DLLs of every host, and ends one that has loaded a graphics driver."""
        for h in list(self.hosts):
            if h.p.running():
                try:
                    h.modules.update(h.p.modules())
                except OSError:
                    continue
                bad = [m for m in h.modules if win.hardware(m)]
                if bad:
                    self.driver = self.driver or bad[0]
                    h.p.kill()

    def perform(self, number):
        name, limit, f = CHECKS[number]
        say(f"\n{number}. {name}")
        self.problems, self.notes, self.missing = [], [], []
        first, start = len(self.hosts), time.monotonic()
        since, self.deadline = time.time(), start + limit
        watchdog = threading.Timer(limit + 20, self.stuck, (number, name))
        watchdog.daemon = True
        watchdog.start()
        try:
            f(self)
        except Stop:
            pass
        except Driver:
            self.ok("the graphics driver stays out of the host", False, self.driver)
        except Exception as e:  # A mistake in the test is not a pass.
            self.ok("the check itself works", False, f"{type(e).__name__}: {e}")
        for x in self.clients + [h.p for h in self.hosts[first:]]:
            x.kill()
        self.clients.clear()
        took = time.monotonic() - start
        self.ok(f"took less than {limit} s", took < limit, f"{took:.1f} s", quiet=True)
        # A crash is on record before the process is gone, but the log may need a moment.
        if self.hosts[first:]:
            time.sleep(.2)
            bad = win.crashes(since, os.path.basename(self.exe), [h.p.pid for h in self.hosts[first:]])
            self.ok("no crash or hang in Windows' event log", not bad, [f"{b[6]} in {b[3]}" if len(b) > 8 else "hang" for b in bad] or f"{len(self.hosts) - first} hosts")
        left = lambda: self.job.pids() - {os.getpid()}
        self.deadline = time.monotonic() + 3
        try:
            self.until(lambda: not left(), 2)
        except Driver:
            pass
        self.ok("no process left behind", not left(), len(left()) or "", quiet=True)
        watchdog.cancel()
        result = "FAIL" if self.problems else "not run" if self.missing else "pass"
        self.table[number] = (name, result, took, "; ".join(self.problems[:3] or self.missing + self.notes))

    def stuck(self, number, name):
        self.table[number] = (name, "FAIL", CHECKS[number][1], "did not come to an end")
        self.finish()

    def finish(self):
        width = max(len(n) for n, *_ in CHECKS.values())
        say(f"\n{'check':<{width + 3}} result   seconds  details")
        for number, (name, *_) in sorted(CHECKS.items()):
            if number in self.table:
                _, result, took, more = self.table[number]
                say(f"{number}. {name:<{width}} {result:<8} {took:>7.1f}  {more}")
        results = [r for _, r, *_ in self.table.values()]
        code = 1 if "FAIL" in results else 2 if "not run" in results else 0
        say(["\nAll passed.", "\nFAILED.", "\nNothing failed, but not everything could be run."][code])
        self.clean_up()
        sys.stdout.flush()
        os._exit(code)  # Windows ends whatever is still in the job.

    def clean_up(self):
        for h in self.hosts:
            h.p.kill()
        if self.a.logs:
            os.makedirs(self.a.logs, exist_ok=True)
            for h in self.hosts:
                for f in h.log_files():
                    if not h.secret_in(f.read_text("utf-8", "replace")):
                        shutil.copy(f, self.a.logs)
        shutil.rmtree(self.tmp, ignore_errors=True)


class Host:
    def __init__(self, run, window=False, like=None, watched=False, group=win.NEW_GROUP):
        """`like`: another host whose port and key this one shares. In a group of its own a program never hears Ctrl+C."""
        self.run, self.window, self.modules = run, window, set()
        self.port = like.port if like else run.port()
        self.key = like.key if like else run.tmp / f"{len(run.hosts)}.key"
        args = [run.exe, "--test-pattern", "--software", "--window" if window else "--no-window", "--view-only",
                "--bind", "127.0.0.1", "--port", str(self.port), "--config", str(self.key)]
        self.asked = None
        self.watch = win.Watched(args, run.env, run.desk.name, group) if watched else None
        self.p = self.watch.process if watched else win.Process(args, run.env, run.desk.name, group)
        run.hosts.append(self)

    def listening(self):
        return self.port in win.udp_port(self.p.pid) and self.key.exists()

    def ready(self, quiet=True):
        """Waits until a phone could connect."""
        if self.watch:
            self.run.until(lambda: self.watch.driver or self.listening() or not self.p.running(), 15)
            self.run.driver = self.run.driver or self.watch.driver
        up = self.run.until(lambda: self.listening() or not self.p.running(), 10) and self.p.running()
        more = f"{(time.monotonic() - self.p.born) * 1000:.0f} ms" if up else self.last_words()
        self.run.must("the host starts and listens", up, more, quiet)
        return self

    def last_words(self):
        if self.p.running():
            return "still running, but not listening"
        text = [x for x in win.console_text().splitlines() if re.search("[a-z]{3}", x)]
        return f"exit code {self.p.code():#x}: {' '.join(text[-2:])[-200:]}"

    def handle(self):
        return next(iter(self.run.desk.windows(self.p.pid, "PCRemoteWindow")), None)

    def dialog(self):
        return next((d for d in self.run.desk.windows(self.p.pid, "#32770") if win.visible(d)), None)

    def ask(self, how):
        """Asks it to end like a person would. The time counts from here."""
        if how == "window":
            window = self.run.until(self.handle, 5)
            self.run.must("the host has a window", window, quiet=True)
            self.asked = time.monotonic()
            win.post(window, WM_CLOSE)
            if self.run.until(lambda: self.dialog() or not self.p.running(), 1.5) and self.p.running():
                self.asked = time.monotonic()  # "The phone is disconnected... Quit?"
                win.post(self.dialog(), WM_COMMAND, OK_BUTTON)
        else:
            self.asked = time.monotonic()
            self.run.must("the signal is sent", win.ctrl(self.p.pid if how == "break" else None), quiet=True)

    def end(self, how="break", name="ends", quiet=True):
        self.ask(how)
        return self.ended(name, quiet)

    def ended(self, name="ends", quiet=True):
        """Everything that must be true of a host that was asked to end."""
        gone = self.p.wait(END_LIMIT + 1)
        took = time.monotonic() - self.asked
        code = self.p.code() if gone else None
        self.run.ok(f"{name}: in time and with exit code 0", gone and took <= END_LIMIT and code == 0,
                    f"{took * 1000:.0f} ms, exit code {code:#x}" if gone else f"still running after {took:.1f} s", quiet)
        self.p.kill()
        self.run.ok(f"{name}: the port is free again", not win.udp_port(self.p.pid), quiet=True)
        self.check_log(gone and code == 0)
        return took

    def log_files(self):
        return list((self.run.tmp / "local" / "PC Remote" / "logs").glob(f"*_{self.p.pid}.log"))

    def secret_in(self, text):
        """True if the text contains the pairing key in any usual form, or a pairing code."""
        text = text.lower()
        if not self.key.exists():  # It ended before it had made one.
            return "pcr1:" in text or re.search("[0-9a-f]{64}", text) is not None
        try:
            key = bytes.fromhex(self.key.read_text().strip())
        except (OSError, ValueError):
            return True  # Cannot tell.
        digits = re.sub(r"[^0-9a-z]", "", text)
        forms = [key.hex(), base64.b64encode(key).decode().lower().rstrip("=")]
        numbers = ",".join(map(str, key))
        return "pcr1:" in text or any(f in text for f in forms) or key.hex()[:32] in digits or numbers in re.sub(r"\s", "", text)

    def check_log(self, clean):
        """Collects for check 6 what is wrong with this host's log."""
        files, bad = self.log_files(), self.run.log_problems
        self.run.logs += 1
        if len(files) != 1:
            return bad.append(f"{len(files)} log files for one start")
        text = files[0].read_text("utf-8", "replace")
        if not (text.startswith("Stripes ") and "commit" in text.split("\n")[0] and f"process {self.p.pid}" in text):
            bad.append("no header")
        says = re.search(r"\bclean", "\n".join(text.splitlines()[-10:]), re.I) is not None
        if says != clean:
            bad.append("does not say clean" if clean else "says clean after a bad end")
        if self.secret_in(text):
            bad.append("contains the pairing key or code")


class Client:
    """The phone's side: e2e_client, whose lines are collected as they come."""

    def __init__(self, host, frames=None, secs=10, vanish=False):
        self.run, self.events = host.run, []
        args = [self.run.client, "--addr", f"127.0.0.1:{host.port}", "--key-file", str(host.key), "--secs", str(secs)]
        args += ["--frames", str(frames)] if frames else []
        args += ["--end", "vanish"] if vanish else []
        self.p = subprocess.Popen(args, env=self.run.env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, creationflags=win.NO_WINDOW)
        self.reader = threading.Thread(target=lambda: self.events.extend(map(json.loads, self.p.stdout)), daemon=True)
        self.reader.start()
        self.run.clients.append(self)

    def get(self, kind):
        return next((e for e in reversed(self.events) if e["event"] == kind), None)

    def streaming(self, quiet=True):
        """Waits for the first picture."""
        first = self.run.until(lambda: self.get("first") or self.p.poll() is not None, 6) and self.get("first")
        self.run.must("the picture comes", first, "connected" if self.get("connected") else "no connection", quiet)
        return self

    def done(self, limit=15):
        """Waits for the end and returns the summary, or an empty one."""
        self.run.until(lambda: self.p.poll() is not None, limit)
        self.kill()
        return self.get("end") or {"frames": 0, "ms": 0, "longest_ms": 0}

    def rate(self):
        first, end = self.get("first"), self.get("end")
        return (end["frames"] - 1) / (end["ms"] - first["ms"]) * 1000 if first and end and end["ms"] > first["ms"] else 0

    def kill(self):
        if self.p.poll() is None:
            self.p.kill()
        self.p.wait(5)
        self.reader.join(5)


def watch(run, window):
    """One whole life of a host under supervision: start, stream, end."""
    kind = "with a window" if window else "without a window"
    h = Host(run, window, watched=True)
    if window:
        run.until(lambda: h.watch.driver or h.listening() or not h.p.running(), 15)
        if not h.p.running() and "unknown option --window" in win.console_text():
            run.window = False
            return
    h.ready()
    c = Client(h, frames=20).done()
    h.end("window" if window else "break", f"{kind}, watched")
    h.watch.join(5)
    names = {os.path.basename(m).lower() for m in h.watch.loaded}
    run.driver = run.driver or h.watch.driver
    if run.driver:
        raise Driver
    run.ok(f"{kind}: streams and never loads a graphics driver or its encoder", c["frames"] >= 20 and names, f"{len(names)} DLLs seen loading, {c['frames']} frames")
    run.ok(f"{kind}: no crash", not h.watch.crash, h.watch.crash or "", quiet=True)
    if window:
        run.notes.append("Direct3D in software for the window" if "d3d10warp.dll" in names else "no Direct3D device")
    else:
        # d3d11.dll itself is always there, because the exe is linked to it. This one comes with a device.
        run.ok(f"{kind}: no Direct3D device, not even a software one", "d3d10warp.dll" not in names)


@check(2, "graphics chip left alone", 40)
def graphics(run):
    watch(run, False)
    watch(run, True)
    if not run.window:
        run.missing.append("the host has no --window option, so nothing here covers its window")
        say("        the host does not know --window: every check of the window is left out")


@check(1, "start, stream, reconnect", 30)
def stream(run):
    h = Host(run).ready(quiet=False)

    def connect(name, frames, vanish=False):
        c = Client(h, frames=frames, vanish=vanish)
        r = c.done()
        first = c.get("first") or {"ms": 0, "key": False, "hevc": False, "units": []}
        run.ok(f"{name}: {frames} frames", r["frames"] >= frames, f"first after {first['ms']:.0f} ms, {c.rate():.1f}/s, longest gap {r['longest_ms']:.0f} ms")
        # Parameter sets and a picture that needs no other one.
        wanted = [{32, 33, 34}, {19, 20, 21}] if first["hevc"] else [{7, 8}, {5}]
        run.ok(f"{name}: the first one is a keyframe a decoder can start with",
               first["key"] and wanted[0] <= set(first["units"]) and wanted[1] & set(first["units"]), quiet=True)
        run.ok(f"{name}: no gap over half a second", r["longest_ms"] < 500, r["longest_ms"], quiet=True)
        run.ok(f"{name}: the host keeps running", h.p.running(), quiet=True)
        return c.rate()

    rate = connect("first connection", 75)
    connect("second connection", 60)
    connect("a phone that vanishes", 15, vanish=True)
    connect("connecting again after that", 60)
    run.notes.append(f"{rate:.1f} frames/s")
    h.end()


@check(3, "ends cleanly", 45)
def ends(run):
    slowest = 0
    for how, streaming, name in [
        ("break", False, "Ctrl+Break, idle"), ("c", False, "Ctrl+C, idle"), ("break", True, "Ctrl+Break while streaming"),
        ("c", True, "Ctrl+C while streaming"), ("window", False, "window closed, idle"), ("window", True, "window closed while streaming"),
        ("window", None, "window closed while starting"),
    ]:
        if how == "window" and not run.window:
            run.missing.append("closing the window")
            continue
        h = Host(run, window=how == "window", group=0 if how == "c" else win.NEW_GROUP)
        if streaming is not None:
            h.ready()
        if streaming:
            Client(h, secs=20).streaming()
            time.sleep(.3)
        slowest = max(slowest, h.end(how, name, quiet=False))
    run.notes.append(f"slowest {slowest * 1000:.0f} ms")


@check(4, "many starts and connections", 60)
def many(run):
    CHECKS[4] = (CHECKS[4][0], 60 + run.a.starts + run.a.connections, many)
    slow = []
    for i in range(run.a.starts):
        window = run.window and i % 3 == 2
        h = Host(run, window)
        # Every other window is closed as soon as it is there, while the rest is still starting.
        if not (window and i % 2):
            h.ready()
        slow.append(h.end("window" if window else "break", f"start {i + 1}"))
        if len(run.problems) > 3:
            raise Stop
    run.ok(f"{len(slow)} starts and ends", True, f"slowest end {max(slow) * 1000:.0f} ms")

    h = Host(run, run.window).ready()
    seen = []
    for i in range(run.a.connections):
        r = Client(h, frames=5).done()
        run.must(f"connection {i + 1} streams", r["frames"] >= 5, quiet=True)
        seen.append(settle(run, h))
    # The first ones fill caches; after that nothing may grow.
    size = max(1, len(seen) // 6)
    early, late = seen[size * 2:size * 3], seen[-size:]
    grown = {k: statistics.median(x[k] for x in late) - statistics.median(x[k] for x in early) for k in seen[0]}
    allowed = {"memory": 8, "handles": 8, "threads": 2, "gdi": 3, "user": 3}
    run.ok(f"{len(seen)} connections to one host: nothing grows", all(grown[k] <= allowed[k] for k in grown),
           ", ".join(f"{k} {seen[-1][k]:.0f} ({v:+.0f})" for k, v in grown.items()) + ", memory in MB")
    if not run.window:
        run.missing.append("windows, and GDI/USER objects of one")
    h.end("window" if run.window else "break")


def settle(run, h):
    """What the host uses once it has put the last session away."""
    last, same = None, 0
    end = time.monotonic() + 1.5
    while time.monotonic() < end and same < 3:
        time.sleep(.04)
        now = h.p.usage()
        shape = (now["threads"], now["handles"])
        last, same = shape, same + 1 if shape == last else 0
    return now


@check(5, "second copy while the first ends", 30)
def second(run):
    for window in (False, True):
        if window and not run.window:
            run.missing.append("the same with windows")
            continue
        name = "with windows" if window else "without windows"
        first = Host(run, window).ready()
        Client(first, secs=20).streaming()
        first.ask("window" if window else "break")
        other = Host(run, window, like=first)
        first.ended(f"{name}, the first")
        up = run.until(lambda: other.listening() or not other.p.running(), 6) and other.p.running()
        if run.ok(f"{name}: the second copy takes over", up, f"{(time.monotonic() - other.p.born) * 1000:.0f} ms" if up else other.last_words()):
            r = Client(other, frames=15).done()
            run.ok(f"{name}: and a paired phone can connect to it", r["frames"] >= 15, quiet=True)
            other.end("window" if window else "break", f"{name}, the second")


@check(7, "processor use", 30)
def processor(run):
    h = Host(run, run.window).ready()
    cores = os.cpu_count()

    def share(seconds):
        a, t = h.p.cpu(), time.monotonic()
        time.sleep(seconds)
        return (h.p.cpu() - a) / (time.monotonic() - t)

    time.sleep(.5)
    before = share(2)
    c = Client(h, secs=6)
    c.streaming()
    time.sleep(1)
    busy = share(4)
    r = c.done()
    settle(run, h)
    after = share(2.5)
    run.ok("30 frames a second", 27 <= c.rate() <= 33, f"{c.rate():.1f}, {r['frames']} frames")
    run.ok(f"streaming takes at most {run.a.max_share} % of the PC", busy / cores * 100 <= run.a.max_share, f"{busy / cores * 100:.1f} %, or {busy * 100:.0f} % of one of {cores} cores")
    for name, idle in (("before", before), ("after", after)):
        run.ok(f"idle {name} a connection: at most 2 % of one core", idle <= .02, f"{idle * 100:.1f} %")
    run.notes.append(f"{busy / cores * 100:.1f} % of the PC, idle {max(before, after) * 100:.1f} % of a core")
    h.end("window" if run.window else "break")


@check(6, "log file", 20)
def log(run):
    # A host that is killed must not claim a clean end, and must not be in the way of the next one.
    h = Host(run).ready()
    Client(h, secs=10).streaming()
    h.p.kill()
    h.check_log(False)
    again = Host(run, like=h).ready()
    run.ok("starts again after being killed, same key", Client(again, frames=15).done()["frames"] >= 15)
    again.end()
    kinds = {p: run.log_problems.count(p) for p in run.log_problems}
    for what, wrong in [
        ("every start writes one log file", [k for k in kinds if "log files" in k]), ("with the header", ["no header"]),
        ('it says "clean" after a clean end, and only then', ["does not say clean", "says clean after a bad end"]),
        ("it never contains the pairing key or a pairing code", ["contains the pairing key or code"]),
    ]:
        n = sum(kinds.get(w, 0) for w in wrong)
        run.ok(what, not n, f"{n} of {run.logs} wrong" if n else f"{run.logs} logs")


@check(8, "soak", 60)
def soak(run):
    seconds = run.a.soak * 60
    h = Host(run, run.window).ready()
    c = Client(h, secs=seconds).streaming()
    start, seen, stalls = time.monotonic(), [], 0
    while h.p.running() and c.p.poll() is None:
        run.until(lambda: c.p.poll() is not None, 5, every=.25)
        if h.p.running():
            seen.append(h.p.usage())
        tick = c.get("tick")
        stalls += tick is not None and tick["quiet_ms"] > 1000
        if len(seen) % 12 == 0:
            say(f"        {time.monotonic() - start:.0f} s: {tick['frames']} frames, {seen[-1]['memory']:.0f} MB, {seen[-1]['handles']} handles")
    r = c.done()
    run.ok(f"{run.a.soak} minutes of streaming", r["ms"] >= seconds * 990 and h.p.running(), f"{r['frames']} frames, {c.rate():.1f}/s, longest gap {r['longest_ms']:.0f} ms")
    run.ok("no gap over a second", not stalls and r["longest_ms"] < 1000)
    third = max(1, len(seen) // 3)
    grown = {k: statistics.median(x[k] for x in seen[-third:]) - statistics.median(x[k] for x in seen[:third]) for k in seen[0]}
    run.ok("nothing grows", grown["memory"] < 20 and grown["handles"] < 20, ", ".join(f"{k} {v:+.0f}" for k, v in grown.items()))
    h.end("window" if run.window else "break")


def inside(a):
    # When the outer process goes away, however that happens, so does this one, and its job with it.
    threading.Thread(target=lambda: (sys.stdin.buffer.read(), os._exit(3)), daemon=True).start()
    # A shell may have told us to ignore Ctrl+C, and the hosts would inherit that.
    win.k.SetConsoleCtrlHandler(None, False)
    run = Run(a)
    CHECKS[8] = ("soak", a.soak * 60 + 60, soak)
    order = [2, 1, 3, 5, 4, 7] + ([8] if a.soak else []) + [6]
    if a.only:
        order = [n for n in order if n == 2 or n in a.only]
    with win.every(.1, run.look):
        for number in order:
            if run.driver:
                run.table[number] = (CHECKS[number][0], "not run", 0, "stopped, because the host used the graphics chip")
            else:
                run.perform(number)
    run.finish()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", required=True, type=os.path.abspath)
    p.add_argument("--client", required=True, type=os.path.abspath)
    p.add_argument("--only", type=lambda x: [int(n) for n in x.split(",")])
    p.add_argument("--soak", type=float, default=0)
    p.add_argument("--starts", type=int, default=10)
    p.add_argument("--connections", type=int, default=12)
    p.add_argument("--max-share", type=float, default=50, help="most of the PC's processor time streaming may take, in %%")
    p.add_argument("--logs", type=os.path.abspath)
    a = p.parse_args()
    for f in (a.host, a.client):
        if not os.path.isfile(f):
            p.error(f"{f} does not exist")
    if os.environ.get("PCR_E2E_INSIDE"):
        return inside(a)
    # Again with a console of its own that has no window: hosts attach to it, and Ctrl+C there reaches nobody else.
    env = {**os.environ, "PCR_E2E_INSIDE": "1"}
    q = subprocess.Popen([sys.executable, "-u", os.path.abspath(__file__), *sys.argv[1:]], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=win.NO_WINDOW)
    try:
        for line in q.stdout:
            sys.stdout.write(line.decode("utf-8", "replace").rstrip() + "\n")
            sys.stdout.flush()
        sys.exit(q.wait(30))
    finally:
        if q.poll() is None:
            q.kill()


if __name__ == "__main__":
    main()
