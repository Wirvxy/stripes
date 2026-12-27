"""What e2e.py needs from Windows: a desktop nobody sees, processes and what they use. Only reads."""
import contextlib
import ctypes as C
import ctypes.wintypes as W
import os
import queue
import re
import subprocess
import threading
import time

k, u, n, ip = (C.WinDLL(x, use_last_error=True) for x in ("kernel32", "user32", "ntdll", "iphlpapi"))
P, B, D, H, S = C.c_void_p, W.BOOL, W.DWORD, W.HANDLE, W.LPCWSTR
ENUM = C.WINFUNCTYPE(B, W.HWND, W.LPARAM)
for f, result, *takes in [
    (k.CreateProcessW, B, S, W.LPWSTR, P, P, B, D, W.LPWSTR, S, P, P), (k.TerminateProcess, B, H, W.UINT),
    (k.WaitForSingleObject, D, H, D), (k.GetExitCodeProcess, B, H, P), (k.CloseHandle, B, H), (k.ResumeThread, D, H),
    (k.GetProcessTimes, B, H, P, P, P, P), (k.GetProcessHandleCount, B, H, P), (k.K32GetProcessMemoryInfo, B, H, P, D),
    (k.K32EnumProcessModulesEx, B, H, P, D, P, D), (k.K32GetModuleFileNameExW, D, H, H, W.LPWSTR, D),
    (k.ReadProcessMemory, B, H, P, P, C.c_size_t, P), (k.CreateToolhelp32Snapshot, H, D, D), (k.Thread32First, B, H, P),
    (k.Thread32Next, B, H, P), (k.CreateJobObjectW, H, P, S), (k.SetInformationJobObject, B, H, C.c_int, P, D),
    (k.QueryInformationJobObject, B, H, C.c_int, P, D, P), (k.AssignProcessToJobObject, B, H, H), (k.GetCurrentProcess, H),
    (k.GenerateConsoleCtrlEvent, B, D, D), (k.SetConsoleCtrlHandler, B, P, B), (k.WaitForDebugEvent, B, P, D),
    (k.ContinueDebugEvent, B, D, D, D), (k.GetFinalPathNameByHandleW, D, H, W.LPWSTR, D, D), (k.GetStdHandle, H, D),
    (k.GetConsoleScreenBufferInfo, B, H, P), (k.ReadConsoleOutputCharacterW, B, H, W.LPWSTR, D, D, P),
    (k.CreateFileW, H, S, D, D, P, D, D, H), (n.RtlGetUnloadEventTraceEx, None, P, P, P),
    (u.CreateDesktopW, H, S, S, P, D, D, P), (u.SetThreadDesktop, B, H), (u.EnumDesktopWindows, B, H, ENUM, W.LPARAM),
    (u.GetWindowThreadProcessId, D, W.HWND, P), (u.GetClassNameW, C.c_int, W.HWND, W.LPWSTR, C.c_int),
    (u.GetWindowTextW, C.c_int, W.HWND, W.LPWSTR, C.c_int), (u.PostMessageW, B, W.HWND, W.UINT, W.WPARAM, W.LPARAM),
    (u.CreateWindowExW, W.HWND, D, S, S, D, *[C.c_int] * 4, W.HWND, H, H, P), (u.SetForegroundWindow, B, W.HWND),
    (u.GetMessageW, B, P, W.HWND, W.UINT, W.UINT), (u.DispatchMessageW, C.c_ssize_t, P), (u.GetGuiResources, D, H, D), (u.IsWindowVisible, B, W.HWND), (ip.GetExtendedUdpTable, D, P, P, B, D, D, D),
]:
    f.restype, f.argtypes = result, takes


def need(ok, what):
    if not ok:
        raise C.WinError(C.get_last_error(), what)
    return ok


class StartupInfo(C.Structure):
    _fields_ = [("cb", D), ("r", W.LPWSTR), ("desk", W.LPWSTR), ("title", W.LPWSTR), ("n", D * 8), ("w", W.WORD * 2), ("b", P), ("h", H * 3)]


class ProcessInfo(C.Structure):
    _fields_ = [("process", H), ("thread", H), ("pid", D), ("tid", D)]


class Memory(C.Structure):
    _fields_ = [("cb", D), ("faults", D)] + [(x, C.c_size_t) for x in ("peak", "working", "a", "b", "c", "d", "file", "peakfile", "private")]


class Thread(C.Structure):
    _fields_ = [("size", D), ("usage", D), ("tid", D), ("pid", D), ("base", C.c_long), ("delta", C.c_long), ("flags", D)]


class JobLimits(C.Structure):
    _fields_ = [("times", C.c_longlong * 2), ("flags", D), ("sets", C.c_size_t * 2), ("count", D), ("affinity", C.c_size_t),
                ("priority", D), ("scheduling", D), ("io", C.c_ulonglong * 6), ("memory", C.c_size_t * 4)]


class DebugEvent(C.Structure):
    # The union holds pointers, so it starts at a multiple of 8.
    _fields_ = [("code", D), ("pid", D), ("tid", D), ("pad", D), ("data", C.c_ubyte * 160)]


class Unloaded(C.Structure):
    _fields_ = [("base", P), ("size", C.c_size_t), ("sequence", D), ("stamp", D), ("sum", D), ("name", C.c_wchar * 32), ("version", D * 2)]


class Job:
    """Holds this process and everything it starts. When this process ends, however that happens, Windows ends the rest."""

    def __init__(self):
        self.h = need(k.CreateJobObjectW(None, None), "job")
        limits = JobLimits(flags=0x2000)
        need(k.SetInformationJobObject(self.h, 9, C.byref(limits), C.sizeof(limits)), "job limits")
        need(k.AssignProcessToJobObject(self.h, k.GetCurrentProcess()), "job member")

    def pids(self):
        ids = (C.c_size_t * 501)()
        need(k.QueryInformationJobObject(self.h, 3, ids, C.sizeof(ids), None), "job list")
        return set(ids[1:1 + (ids[0] >> 32)])


class Desktop:
    """A desktop of its own for everything started here, so that nothing appears on the user's screen."""

    def __init__(self):
        self.name = f"pcr-e2e-{os.getpid()}"
        self.h = need(u.CreateDesktopW(self.name, None, None, 0, 0x10000000, None), "desktop")
        need(u.SetThreadDesktop(self.h), "desktop of this thread")
        there = threading.Event()
        threading.Thread(target=self._settle, args=(there,), daemon=True).start()
        there.wait(5)

    def _settle(self, there):
        """A window of our own that is there first. Windows puts its input language bar, with a Direct3D device, into
        the first program with a window on a new desktop; that must not be the host."""
        u.SetThreadDesktop(self.h)
        window = u.CreateWindowExW(0, "STATIC", "e2e", 0x10000000, 0, 0, 10, 10, None, None, None, None)
        u.SetForegroundWindow(window)
        message = (C.c_ulonglong * 6)()
        while u.GetMessageW(message, None, 0, 0) > 0:
            u.DispatchMessageW(message)
            there.set()

    def windows(self, pid, kind):
        """Windows of this class that belong to the process."""
        found = []

        def each(h, _):
            owner, name = D(), C.create_unicode_buffer(64)
            u.GetWindowThreadProcessId(h, C.byref(owner))
            if owner.value == pid and u.GetClassNameW(h, name, 64) and name.value == kind:
                found.append(h)
            return True

        u.EnumDesktopWindows(self.h, ENUM(each), 0)
        return found


def title(window):
    text = C.create_unicode_buffer(200)
    u.GetWindowTextW(window, text, 200)
    return text.value


def visible(window):
    return bool(u.IsWindowVisible(window))


def post(window, message, w=0):
    return bool(u.PostMessageW(window, message, w, 0))


NEW_GROUP, NO_WINDOW, UNICODE, DEBUG = 0x200, 0x08000000, 0x400, 2


class Process:
    """A program on the test's desktop. It gets no output handles, like one started from a console or by a double click."""

    def __init__(self, command, env, desk, flags=0):
        start, info = StartupInfo(desk=desk), ProcessInfo()
        start.cb = C.sizeof(start)
        block = "".join(f"{a}={b}\0" for a, b in sorted(env.items(), key=lambda x: x[0].upper())) + "\0"
        line = C.create_unicode_buffer(subprocess.list2cmdline(command))
        need(k.CreateProcessW(None, line, None, None, False, flags | UNICODE, C.create_unicode_buffer(block, len(block)), None, C.byref(start), C.byref(info)), "start")
        k.CloseHandle(info.thread)
        self.h, self.pid, self.born = info.process, info.pid, time.monotonic()

    def wait(self, seconds):
        """True once it has ended."""
        return k.WaitForSingleObject(self.h, max(0, int(seconds * 1000))) == 0

    def running(self):
        return not self.wait(0)

    def code(self):
        c = D()
        need(k.GetExitCodeProcess(self.h, C.byref(c)), "exit code")
        return c.value

    def kill(self):
        if self.running():
            k.TerminateProcess(self.h, 0xDEAD)
            self.wait(5)

    def lifetime(self):
        """Seconds between start and end, from Windows' own record."""
        t = self._times()
        return (t[1] - t[0]) / 1e7

    def ended_at(self):
        return self._times()[1] / 1e7 - 11_644_473_600

    def _times(self):
        t = [C.c_ulonglong() for _ in range(4)]
        need(k.GetProcessTimes(self.h, *map(C.byref, t)), "times")
        return [x.value for x in t]

    def cpu(self):
        """Processor seconds used so far."""
        return sum(self._times()[2:]) / 1e7

    def usage(self):
        m, handles = Memory(), D()
        need(k.K32GetProcessMemoryInfo(self.h, C.byref(m), C.sizeof(m)), "memory")
        need(k.GetProcessHandleCount(self.h, C.byref(handles)), "handles")
        return {"memory": m.private / 2**20, "handles": handles.value, "threads": self._threads(),
                "gdi": u.GetGuiResources(self.h, 0), "user": u.GetGuiResources(self.h, 1)}

    def _threads(self):
        snap, t, count = k.CreateToolhelp32Snapshot(4, 0), Thread(), 0
        t.size = C.sizeof(t)
        more = k.Thread32First(snap, C.byref(t))
        while more:
            count += t.pid == self.pid
            more = k.Thread32Next(snap, C.byref(t))
        k.CloseHandle(snap)
        return count

    def modules(self):
        """Every DLL in the process now, by path, and by name those it has already let go (Windows keeps the last 64)."""
        found, size, path = (H * 1024)(), D(), C.create_unicode_buffer(600)
        if not k.K32EnumProcessModulesEx(self.h, found, C.sizeof(found), C.byref(size), 3):
            return []  # Still starting, or just ended.
        names = [path.value for m in found[:size.value // C.sizeof(H)] if k.K32GetModuleFileNameExW(self.h, m, path, 600)]
        return names + self._unloaded()

    def _unloaded(self):
        size, count, where = P(), P(), P()
        n.RtlGetUnloadEventTraceEx(C.byref(size), C.byref(count), C.byref(where))
        one, many, array = D.from_address(size.value).value, D.from_address(count.value).value, P()
        # ntdll is at the same address in every process, so ours tells where the other one keeps its list.
        if not k.ReadProcessMemory(self.h, where, C.byref(array), 8, None) or not array.value:
            return []
        raw = C.create_string_buffer(one * many)
        if not k.ReadProcessMemory(self.h, array, raw, len(raw), None):
            return []
        every = [Unloaded.from_buffer_copy(raw, i * one) for i in range(many)]
        return [e.name for e in every if e.base]


def hardware(path):
    """True for the parts of a graphics driver that a program loads: drivers live in the driver store, or have these names."""
    name = path.replace("/", "\\").split("\\")[-1].lower()
    known = r"ig\d|igd|igc|igvk|iga64|igx|mfx|libmfx|libvpl|intel|nv(wgf|d3d|enc|api|64|oglv|cuda|cuvid)|ati|amd(?!64)|amf"
    return "\\driverstore\\" in path.lower() or re.match(known, name) is not None


class Watched(threading.Thread):
    """Runs a program as a debugger does: Windows stops it at every DLL it loads, before that DLL runs one instruction.
    At the first part of a graphics driver the program is ended on the spot."""

    def __init__(self, *command):
        super().__init__(daemon=True)
        self.command, self.started = command, queue.Queue()
        self.loaded, self.driver, self.crash, self.process = [], None, None, None
        self.start()
        self.process = self.started.get(timeout=20)
        if isinstance(self.process, Exception):
            raise self.process

    def run(self):
        command, env, desk, flags = self.command
        try:
            # The debugger must be the thread that started the program. The variable keeps the ordinary heap.
            p = Process(command, {**env, "_NO_DEBUG_HEAP": "1"}, desk, flags | DEBUG)
        except OSError as e:
            return self.started.put(e)
        self.started.put(p)
        e = DebugEvent()
        while True:
            if not k.WaitForDebugEvent(C.byref(e), 200):
                if p.wait(0):
                    return
                continue
            answer = 0x00010002
            if e.code in (3, 6):  # Process created, DLL loaded: both begin with a handle of the file.
                file, path = P.from_buffer(e.data).value, C.create_unicode_buffer(600)
                k.GetFinalPathNameByHandleW(file, path, 600, 0)
                k.CloseHandle(file)
                self.loaded.append(path.value.removeprefix("\\\\?\\"))
                if e.code == 6 and hardware(path.value) and not self.driver:
                    self.driver = self.loaded[-1]
                    k.TerminateProcess(p.h, 0xBAD)
            elif e.code == 1:
                code, first = D.from_buffer(e.data).value, D.from_buffer(e.data, 152).value
                if code not in (0x80000003, 0x4000001F):
                    answer = 0x80010001  # Not ours: the program handles it, or crashes.
                    if not first:
                        self.crash = f"0x{code:08X}"
            k.ContinueDebugEvent(e.pid, e.tid, answer)
            if e.code == 5:
                return


def ctrl(break_group=None):
    """Ctrl+Break to one process group, or Ctrl+C to all on this console, as if typed. This process ignores it."""
    if break_group:
        return bool(k.GenerateConsoleCtrlEvent(1, break_group))
    k.SetConsoleCtrlHandler(None, True)
    ok = k.GenerateConsoleCtrlEvent(0, 0)
    time.sleep(.1)
    # Not inherited by the next program we start.
    k.SetConsoleCtrlHandler(None, False)
    return bool(ok)


def console_text():
    """What is on this process's console, which has no window. May contain a pairing code: never print it as it is."""
    h = k.CreateFileW("CONOUT$", 0xC0000000, 3, None, 3, 0, None)
    info, text, got = (C.c_short * 11)(), C.create_unicode_buffer(40_000), D()
    if not k.GetConsoleScreenBufferInfo(h, info):
        return ""
    wide = info[0]
    k.ReadConsoleOutputCharacterW(h, text, min(wide * (info[3] + 1), 39_999), 0, C.byref(got))
    k.CloseHandle(h)
    lines = [text[i:i + wide].rstrip() for i in range(0, got.value, wide)]
    return "\n".join(x for x in lines if x)


def udp_port(pid):
    """The UDP ports a process listens on."""
    size = D(0)
    ip.GetExtendedUdpTable(None, C.byref(size), False, 2, 1, 0)
    table = (D * (size.value // 4 + 300))()
    size.value = C.sizeof(table)
    if ip.GetExtendedUdpTable(table, C.byref(size), False, 2, 1, 0):
        return []
    rows = [table[1 + 3 * i:4 + 3 * i] for i in range(table[0])]
    return [(p & 0xFF) << 8 | p >> 8 & 0xFF for _, p, owner in rows if owner == pid]


def crashes(since, program, pids):
    """Entries about crashes and hangs in Windows' application log since then, of that program or those processes."""
    ms = int((time.time() - since) * 1000) + 1000
    query = f"*[System[Provider[@Name='Application Error' or @Name='Application Hang'] and TimeCreated[timediff(@SystemTime) <= {ms}]]]"
    r = subprocess.run(["wevtutil", "qe", "Application", f"/q:{query}", "/f:xml", "/c:200", "/rd:true"], capture_output=True, timeout=20, creationflags=NO_WINDOW)
    if r.returncode:
        raise OSError(f"the event log cannot be read ({r.returncode})")
    found, ids = [], {f"{p:x}" for p in pids}
    for event in re.findall(r"<Event .*?</Event>", r.stdout.decode("utf-8", "replace"), re.S):
        data = [x.lower() for x in re.findall(r"<Data[^>]*>([^<]*)</Data>", event)]
        if any(d.removeprefix("0x") in ids for d in data) and program.lower() in data[:1] + [d.split("\\")[-1] for d in data]:
            found.append(data)
    return found


@contextlib.contextmanager
def every(seconds, work):
    """Calls `work` again and again on its own thread for the length of the block."""
    stop = threading.Event()

    def loop():
        while not stop.wait(seconds):
            work()

    t = threading.Thread(target=loop, daemon=True)
    t.start()
    try:
        yield
    finally:
        stop.set()
        t.join(5)
