"""Uses the Android app on a simulated phone like a person would, against a stand-in PC.

  python scripts/android/phone_test.py boot [--gpu host]     start the simulated phone, without a window
  python scripts/android/phone_test.py test STRIPES.apk      pair, look, tap, scroll, type, leave
  python scripts/android/phone_test.py stop                  end the simulated phone this script started

Needs: cargo build --release -p mockhost --bin mockhost. The key is made up for each run. Pictures and logs go to build/phone.
"""
import argparse, io, os, pathlib, re, secrets, subprocess, sys, time
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parents[2]
SDK = pathlib.Path(os.environ.get("ANDROID_HOME", pathlib.Path.home() / "android-sdk"))
OUT = ROOT / "build" / "phone"
AVD = os.environ.get("AVD", "stripes")  # stripes has Android 15, stripes8 Android 8
SERIAL, PORT, APP = "emulator-5580", 47990, "app.stripes"  # not 47800: Stripes itself may be running on this PC
ENV = {**os.environ, "ANDROID_HOME": str(SDK), "ANDROID_SDK_ROOT": str(SDK), "ANDROID_AVD_HOME": str(SDK / "avd")}
HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def adb(*args, timeout=30, binary=False):
    r = subprocess.run([str(SDK / "platform-tools" / "adb.exe"), "-s", SERIAL, *args], capture_output=True, timeout=timeout, creationflags=HIDDEN)
    return r.stdout if binary else (r.stdout + r.stderr).decode("utf-8", "replace").strip()


def until(what, check, limit=20, step=0.3):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        if (v := check()):
            return v
        time.sleep(step)
    picture("failed")
    raise SystemExit(f"FAILED: {what} (after {limit} s)")


def picture(name):
    from PIL import Image
    data = adb("exec-out", "screencap", "-p", binary=True)
    if data[:4] != b"\x89PNG":
        return None
    (OUT / f"{name}.png").write_bytes(data)
    return Image.open(io.BytesIO(data)).convert("RGB")


def views():
    """Everything with a text or a description on the screen, with the middle of its place."""
    adb("shell", "rm -f /data/local/tmp/ui.xml; uiautomator dump /data/local/tmp/ui.xml", timeout=40)  # fails while something moves
    text = adb("exec-out", "cat", "/data/local/tmp/ui.xml", binary=True).decode("utf-8", "replace")
    found = []
    try:
        nodes = ET.fromstring(text).iter("node")
    except ET.ParseError:
        return found
    for n in nodes:
        box = [int(v) for v in re.findall(r"-?\d+", n.get("bounds", ""))]
        if len(box) == 4:
            found.append({"text": n.get("text", ""), "about": n.get("content-desc", ""), "kind": n.get("class", ""), "box": box,
                          "at": ((box[0] + box[2]) // 2, (box[1] + box[3]) // 2)})
    return found


def find(pattern, kind=None):
    for v in views():
        if (kind is None or kind in v["kind"]) and (re.search(pattern, v["text"], re.I) or re.search(pattern, v["about"], re.I)):
            return v


def keyboard():
    return "mInputShown=true" in adb("shell", "dumpsys", "input_method")


def tap(x, y):
    adb("shell", "input", "tap", str(x), str(y))


def press(pattern, limit=15, kind=None):
    v = until(f"no control like '{pattern}' on the screen", lambda: find(pattern, kind), limit)
    tap(*v["at"])


def boot(gpu):
    OUT.mkdir(parents=True, exist_ok=True)
    if adb("get-state") == "device":
        print("the simulated phone is already running"); return
    # The saved state only fits the way of drawing it was saved with.
    saved = (SDK / "avd" / f"{AVD}.avd/snapshots/ready").exists() and gpu == "swiftshader_indirect"
    state = ["-snapshot", "ready", "-no-snapshot-save"] if saved else ["-no-snapshot"]
    log = open(OUT / "emulator.log", "wb")
    p = subprocess.Popen([str(SDK / "emulator" / "emulator.exe"), "-avd", AVD, "-port", SERIAL.split("-")[1], "-no-window", "-no-audio",
                          "-no-boot-anim", *state, "-gpu", gpu, "-accel", "on", *os.environ.get("EMULATOR_OPTIONS", "").split()], stdout=log, stderr=log, env=ENV, creationflags=HIDDEN)
    (OUT / "emulator.pid").write_text(str(p.pid))
    t = time.monotonic()
    while adb("shell", "getprop", "sys.boot_completed") != "1":
        if p.poll() is not None or time.monotonic() - t > 240:
            raise SystemExit("FAILED: the simulated phone did not start, see " + str(OUT / "emulator.log"))
        time.sleep(1)
    for name in ("window_animation_scale", "transition_animation_scale", "animator_duration_scale"):
        adb("shell", "settings", "put", "global", name, "0")
    adb("shell", "settings", "put", "secure", "immersive_mode_confirmations", "confirmed")  # Android's own hint about full screen
    adb("shell", "input", "keyevent", "82")
    while float(adb("shell", "cat", "/proc/loadavg").split()[0]) > 5 and time.monotonic() - t < 120:
        time.sleep(2)  # Android still sets itself up
    print(f"ready after {time.monotonic() - t:.0f} s, Android {adb('shell', 'getprop', 'ro.build.version.release')}, pictures by {gpu}")


def stop():
    print(adb("emu", "kill"))
    for _ in range(30):  # it still answers while it shuts down
        if SERIAL not in subprocess.run([str(SDK / "platform-tools" / "adb.exe"), "devices"], capture_output=True, text=True, creationflags=HIDDEN).stdout:
            break
        time.sleep(1)


def shows_pattern(im):
    """The test video: red, green, blue and white quarters, filling the width of the upright phone in its middle."""
    w, h = im.size
    tall = w * 9 // 16
    want = {(1, 1): (255, 0, 0), (3, 1): (0, 255, 0), (1, 3): (0, 0, 255), (3, 3): (255, 255, 255)}
    return all(max(abs(a - b) for a, b in zip(im.getpixel((w * x // 4 + 20, h // 2 - tall // 2 + tall * y // 4)), c)) < 45 for (x, y), c in want.items())


LOG = OUT / "input.log"


def start_pc(key, clip):
    LOG.unlink(missing_ok=True)
    return subprocess.Popen([str(ROOT / "target" / "release" / "mockhost.exe"), "--clip", str(clip), "--psk", key, "--port", str(PORT), "--log", str(LOG)],
                            stdout=subprocess.DEVNULL, creationflags=HIDDEN)


def lines():
    return LOG.read_text(errors="replace").splitlines() if LOG.exists() else []


def pair(key):
    press(r"^(scan the code|add another pc)$")
    field = until("no field for the code", lambda: find("", "EditText"))
    picture("2-add")
    tap(*field["at"])
    until("the phone's keyboard did not open", keyboard)
    # The stand-in PC's address as the simulated phone sees it. Its key is worthless after this run.
    adb("shell", "input", "text", f"PCR1:TEST-PC:{PORT}:{key}:10.0.2.2")
    press(r"^add this pc$")
    until("the app did not reach the stand-in PC", lambda: "connected" in lines())


PLACES = {}


def bar(name):
    """Presses a button of the bar, which hides itself after 4 seconds: faster than looking at the screen takes."""
    if name not in PLACES:
        def look():
            if (v := find(name)):
                return v
            if (handle := find(r"^show controls$")):
                tap(*handle["at"])
        PLACES[name] = until(f"no button like '{name}' in the bar", look)["at"]
    handle = until("the bar does not hide", lambda: find(r"^show controls$"))
    adb("shell", f"input tap {handle['at'][0]} {handle['at'][1]}; sleep 0.4; input tap {PLACES[name][0]} {PLACES[name][1]}")


def test(apk, clip, seconds):
    OUT.mkdir(parents=True, exist_ok=True)
    key = secrets.token_hex(32)
    pc = start_pc(key, clip)
    events = lambda: [tuple(int(n) for n in re.match(r"event \d+ kind=(\d+) code=(\d+) value=(-?\d+)", l).groups()) for l in lines() if l.startswith("event ")]
    done = []

    def ok(what):
        done.append(what); print("ok   " + what, flush=True)

    try:
        adb("uninstall", APP)
        said = adb("install", "-r", str(apk), timeout=120)
        if "Success" not in said:
            raise SystemExit("FAILED: does not install: " + said[-300:])
        ok("installs")
        adb("logcat", "-c")
        adb("shell", "pm", "grant", APP, "android.permission.CAMERA")
        start = adb("shell", "am", "start", "-W", "-n", f"{APP}/.HomeActivity")
        ok("starts, first screen after " + (re.search(r"TotalTime: (\d+)", start) or ["", "?"])[1] + " ms")
        time.sleep(1); picture("1-first")
        pair(key)
        ok("pairs and connects")
        until("no picture", lambda: (im := picture("3-session")) and shows_pattern(im), limit=15)
        ok("shows the PC's picture")

        w, h = (int(n) for n in re.findall(r"\d+", adb("shell", "wm", "size"))[-2:])
        before = len(events()); tap(w // 2, h // 2)
        until("a tap did not click", lambda: [e for e in events()[before:] if e[0] == 0 or e[0] == 1], limit=8)
        time.sleep(0.6); clicks = events()[before:]
        ok(f"a tap clicks once: {clicks}")
        moves = sum(l.startswith("move") for l in lines())
        adb("shell", "input", "swipe", str(w // 3), str(h // 2), str(2 * w // 3), str(h // 2), "400"); time.sleep(0.4)
        moved = sum(l.startswith("move") for l in lines()) - moves
        if moved < 10:
            raise SystemExit(f"FAILED: a stroke of 400 ms gave only {moved} moves")
        ok(f"a stroke of 400 ms moves the cursor in {moved} steps")

        picture("4-before-typing")
        bar(r"^show keyboard$")
        until("the phone's keyboard did not open", keyboard); time.sleep(0.6); picture("5-keyboard")
        before = len(events()); adb("shell", "input", "text", "Hi5"); time.sleep(1)
        typed = events()[before:]
        if not typed:
            raise SystemExit("FAILED: typing sent nothing")
        ok(f"typing reaches the PC: {typed[:8]}")

        time.sleep(seconds); picture("6-later")
        if lines()[-1:] == ["disconnected"]:
            raise SystemExit("FAILED: the connection did not last")
        ok(f"still connected after {seconds} more seconds")
        adb("shell", "input", "keyevent", "3")
        until("leaving the app did not leave the PC", lambda: "disconnected" in lines(), limit=6)
        ok("leaving the app leaves the PC")
    finally:
        pc.terminate()
        text = adb("logcat", "-d", timeout=60).replace(key, "KEY")
        ours = [l for l in text.splitlines() if re.search(r"FATAL|AndroidRuntime|DEBUG   :|[Ss]tripes|MediaCodec|SurfaceView|ANR in", l)]
        (OUT / "logcat.txt").write_text("\n".join(ours), encoding="utf-8")
        if key in "\n".join(ours) or re.search("PCR1:", text):
            raise SystemExit("FAILED: the pairing code is in Android's log")
        crash = [l for l in ours if re.search(r"FATAL|ANR in|signal \d+ \(SIG", l)]
        if crash:
            print("\n".join(crash[:10])); raise SystemExit("FAILED: the app crashed")
    print(f"{len(done)} checks passed")


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("what", choices=["boot", "test", "stop"]); a.add_argument("apk", nargs="?")
    a.add_argument("--gpu", default="swiftshader_indirect"); a.add_argument("--clip", default=str(ROOT / "ios/Tests/Fixtures/pattern_h264.pcrv"))
    a.add_argument("--seconds", type=int, default=5)
    o = a.parse_args()
    boot(o.gpu) if o.what == "boot" else stop() if o.what == "stop" else test(pathlib.Path(o.apk), o.clip, o.seconds)
