"""Starts Vitro.exe again and again and tells about every start that brought no window.

Usage: starts.py <Vitro.exe> <report> <how many>

Where the graphics have no OpenGL the first copy of the program starts a second one and ends. The log
of the program says when the window is there. If it does not come, the report tells which copies ran,
how they ended, which windows they show and who holds the file "vitro.lock". The last line of the
report is "starts: good" or "starts: PROBLEM".
"""
import ctypes
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes as w

LIMIT = 20.0  # seconds for one start
k32 = ctypes.WinDLL("kernel32", use_last_error=True)
u32 = ctypes.WinDLL("user32", use_last_error=True)


class ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("size", w.DWORD), ("usage", w.DWORD), ("pid", w.DWORD), ("heap", ctypes.c_size_t), ("module", w.DWORD),
        ("threads", w.DWORD), ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD), ("name", w.WCHAR * 260),
    ]


class ModuleEntry(ctypes.Structure):
    _fields_ = [
        ("size", w.DWORD), ("module", w.DWORD), ("pid", w.DWORD), ("usage", w.DWORD), ("own_usage", w.DWORD),
        ("base", ctypes.c_void_p), ("length", w.DWORD), ("handle", w.HMODULE), ("name", w.WCHAR * 256), ("path", w.WCHAR * 260),
    ]


class Holder(ctypes.Structure):
    _fields_ = [
        ("pid", w.DWORD), ("started", w.FILETIME), ("name", w.WCHAR * 256), ("service", w.WCHAR * 64),
        ("kind", ctypes.c_int), ("status", w.ULONG), ("session", w.DWORD), ("restartable", w.BOOL),
    ]


EACH = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
k32.CreateToolhelp32Snapshot.restype = w.HANDLE
k32.CreateToolhelp32Snapshot.argtypes = [w.DWORD, w.DWORD]
k32.Process32FirstW.argtypes = k32.Process32NextW.argtypes = [w.HANDLE, ctypes.POINTER(ProcessEntry)]
k32.Module32FirstW.argtypes = k32.Module32NextW.argtypes = [w.HANDLE, ctypes.POINTER(ModuleEntry)]
k32.OpenProcess.restype = w.HANDLE
k32.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
k32.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
k32.GetExitCodeProcess.argtypes = [w.HANDLE, ctypes.POINTER(w.DWORD)]
k32.CloseHandle.argtypes = [w.HANDLE]
k32.CreateFileW.restype = w.HANDLE
k32.CreateFileW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID, w.DWORD, w.DWORD, w.HANDLE]
u32.EnumWindows.argtypes = [EACH, w.LPARAM]
u32.EnumChildWindows.argtypes = [w.HWND, EACH, w.LPARAM]
u32.GetWindowThreadProcessId.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
u32.GetClassNameW.argtypes = [w.HWND, w.LPWSTR, ctypes.c_int]
u32.IsWindowVisible.argtypes = [w.HWND]
u32.SendMessageTimeoutW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPVOID, w.UINT, w.UINT, ctypes.c_void_p]


def snapshot(kind, pid, entry, first, following):
    """Goes through a list that Windows makes of its processes or of the libraries of one of them."""
    snap = k32.CreateToolhelp32Snapshot(kind, pid)
    entry.size = ctypes.sizeof(entry)
    more = first(snap, ctypes.byref(entry))
    while more:
        yield entry
        more = following(snap, ctypes.byref(entry))
    k32.CloseHandle(snap)


def children(parent):
    """The processes that this one has started and that still run."""
    return [(e.pid, e.name) for e in snapshot(2, 0, ProcessEntry(), k32.Process32FirstW, k32.Process32NextW) if e.parent == parent]


def libraries(pid):
    """The names of the libraries that a process has loaded, without the program itself."""
    names = [e.name.lower() for e in snapshot(8, pid, ModuleEntry(), k32.Module32FirstW, k32.Module32NextW)]
    return {n for n in names if not n.endswith(".exe")}


class Copy:
    """A copy of the program that was started by the first one."""

    def __init__(self, pid, name, at):
        self.pid, self.name, self.at, self.ended = pid, name, at, None
        self.handle = k32.OpenProcess(0x101000, False, pid)  # may wait for its end and ask for its code

    def look(self, now):
        if self.ended is None and self.handle and k32.WaitForSingleObject(self.handle, 0) == 0:
            code = w.DWORD()
            k32.GetExitCodeProcess(self.handle, ctypes.byref(code))
            self.ended = (now, code.value)
        return self.ended

    def tell(self):
        end = f"ended after {self.ended[0]:.3f} s with {self.ended[1]:#x}" if self.ended else "still runs"
        return f"{self.name} {self.pid}, seen after {self.at:.3f} s, {end}"


def text_of(window):
    text, done = ctypes.create_unicode_buffer(512), ctypes.c_size_t()
    u32.SendMessageTimeoutW(window, 0x000D, 512, text, 2, 500, ctypes.byref(done))
    return text.value


def windows_of(pids):
    lines = []

    def each(window, _):
        pid, name = w.DWORD(), ctypes.create_unicode_buffer(128)
        u32.GetWindowThreadProcessId(window, ctypes.byref(pid))
        if pid.value in pids:
            u32.GetClassNameW(window, name, 128)
            inside = []
            u32.EnumChildWindows(window, EACH(lambda child, _: inside.append(text_of(child)) or True), 0)
            seen = "shown" if u32.IsWindowVisible(window) else "hidden"
            lines.append(f"window of {pid.value}: {seen}, {name.value}, {text_of(window)!r}, {[t for t in inside if t]}")
        return True

    u32.EnumWindows(EACH(each), 0)
    return lines


def holders(path):
    """Who has the file open, by the Restart Manager of Windows."""
    rm = ctypes.WinDLL("rstrtmgr")
    session, key = w.DWORD(), ctypes.create_unicode_buffer(64)
    if rm.RmStartSession(ctypes.byref(session), 0, key):
        return ["the Restart Manager did not start"]
    names = (w.LPCWSTR * 1)(str(path))
    rm.RmRegisterResources(session, 1, names, 0, None, 0, None)
    needed, count, reason = w.UINT(), w.UINT(16), w.DWORD()
    found = (Holder * 16)()
    code = rm.RmGetList(session, ctypes.byref(needed), ctypes.byref(count), found, ctypes.byref(reason))
    rm.RmEndSession(session)
    return [f"{h.name} {h.pid}" for h in found[: count.value]] if code == 0 else [f"no list, code {code}"]


def lock_state(lock):
    if not lock.exists():
        return "there is none"
    handle = k32.CreateFileW(str(lock), 0x40000000, 1, None, 3, 0, None)
    error = ctypes.get_last_error() if handle in (None, w.HANDLE(-1).value) else 0
    if not error:
        k32.CloseHandle(handle)
    try:
        written = lock.read_text("utf-8", "replace")
    except OSError as e:
        written = f"not readable: {e}"
    return f"number in it {written!r}, opening it as Vitro does: {f'error {error}' if error else 'works'}, held by {holders(lock) or 'nobody'}"


class Start:
    """One start of the program from the folder it lies in, with new settings.

    took: seconds until the window came, or None.  told: what there is to say if it did not come.
    ran: the foreign libraries of that folder that ran, see planted.rs.  loaded: the names of the
    libraries in use at the end.  `stay`: seconds to wait for more of them once the window is there.
    """

    def __init__(self, exe, stay=0.0):
        self.took, self.told, self.loaded = None, [], set()
        data = pathlib.Path(tempfile.mkdtemp(prefix="vitro-start-"))
        log = data / "vitro.log"
        began = time.perf_counter()
        first = subprocess.Popen([exe, "--data-dir", data], cwd=exe.parent)
        ended, copies, written = None, {}, ""
        while (now := time.perf_counter() - began) < LIMIT:
            for pid, name in children(first.pid):
                if pid not in copies:
                    copies[pid] = Copy(pid, name, now)
            if ended is None and first.poll() is not None:
                ended = now
            written = log.read_text("utf-8", "replace") if log.exists() else ""
            if "window opened" in written:
                self.took = now
                break
            # Nobody is left who could still show it.
            if ended is not None and now > ended + 1 and all([c.look(now) for c in copies.values()]):
                break
            time.sleep(0.004)
        if self.took is None:
            end = "still runs" if ended is None else f"ended after {ended:.3f} s with {first.returncode & 0xFFFFFFFF:#x}"
            self.told = [f"first copy {first.pid}: {end}"]
            self.told += [c.tell() for c in copies.values()] or ["no second copy was seen"]
            self.told += [f"log: {line}" for line in written.splitlines()[-8:]]
            self.told.append(f"vitro.lock: {lock_state(data / 'vitro.lock')}")
            self.told += windows_of({first.pid, *copies})[:12]
        elif stay:
            time.sleep(stay)
            self.loaded = set().union(*(libraries(pid) for pid in (first.pid, *copies)))
        subprocess.run(["taskkill", "/F", "/IM", exe.name], capture_output=True)
        first.wait()
        for c in copies.values():
            if c.handle:
                k32.WaitForSingleObject(c.handle, 5000)
                k32.CloseHandle(c.handle)
        self.ran = sorted(p.name.removesuffix(".ran") for p in exe.parent.glob("*.ran"))
        for p in exe.parent.glob("*.ran"):
            p.unlink()
        shutil.rmtree(data, ignore_errors=True)


def series(exe, count, say):
    """That many starts: (how many brought no window, the foreign libraries that ran)."""
    times, missed, ran = [], 0, set()
    for n in range(1, count + 1):
        start = Start(exe)
        ran.update(start.ran)
        if start.took is None:
            missed += 1
            say(f"start {n}: no window")
        elif start.ran:
            say(f"start {n}: foreign libraries that ran: {', '.join(start.ran)}")
        else:
            times.append(start.took)
        for line in start.told:
            say(f"    {line}")
    if times:
        say(f"window after {statistics.median(times):.2f} s as a rule, {max(times):.2f} s at most")
    say(f"starts without a window: {missed} of {count}")
    return missed, ran


def main():
    exe, report = pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(sys.argv[2]).resolve()
    report.parent.mkdir(parents=True, exist_ok=True)

    def say(text):
        print(text, flush=True)
        with report.open("a", encoding="utf-8") as out:
            out.write(text + "\n")

    k32.SetErrorMode(1)  # A program that cannot start ends at once instead of showing a message.
    missed, _ = series(exe, int(sys.argv[3]), say)
    say(f"starts: {'PROBLEM' if missed else 'good'}")
    sys.exit(1 if missed else 0)


if __name__ == "__main__":
    main()
