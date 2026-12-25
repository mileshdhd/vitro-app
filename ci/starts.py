"""Starts Vitro.exe again and again and tells about every start that brought no window.

Usage: starts.py <Vitro.exe> <report> <how many> [planted.dll]

Where the graphics have no OpenGL the first copy of the program starts a second one and ends. The log
of the program says when the window is there. If it does not come, the report tells which copies ran,
how they ended, which windows they show and who holds the file "vitro.lock". With planted.dll the
program starts among foreign libraries, see planted.py. The last line of the report is
"starts: good" or "starts: PROBLEM".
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

from planted import Program, foreign_names

LIMIT = 15.0  # seconds for one start
k32 = ctypes.WinDLL("kernel32", use_last_error=True)
u32 = ctypes.WinDLL("user32", use_last_error=True)


class ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("size", w.DWORD), ("usage", w.DWORD), ("pid", w.DWORD), ("heap", ctypes.c_size_t), ("module", w.DWORD),
        ("threads", w.DWORD), ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD), ("name", w.WCHAR * 260),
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


def children(parent):
    """The processes that this one has started and that still run."""
    snap, found = k32.CreateToolhelp32Snapshot(2, 0), []
    entry = ProcessEntry(size=ctypes.sizeof(ProcessEntry))
    more = k32.Process32FirstW(snap, ctypes.byref(entry))
    while more:
        if entry.parent == parent:
            found.append((entry.pid, entry.name))
        more = k32.Process32NextW(snap, ctypes.byref(entry))
    k32.CloseHandle(snap)
    return found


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


def start(program, planted):
    """One start: the seconds until the window came, or None and what is to be told about it."""
    folder = pathlib.Path(tempfile.mkdtemp(prefix="vitro-start-"))
    if planted:
        library, names = planted
        shutil.copy(program, folder / "Vitro.exe")
        program = folder / "Vitro.exe"
        for name in names:
            shutil.copy(library, folder / name)
    data = folder / "data"
    log = data / "vitro.log"
    began = time.perf_counter()
    first = subprocess.Popen([program, "--data-dir", data], cwd=folder)
    first_ended, copies, written, took = None, {}, "", None
    while (now := time.perf_counter() - began) < LIMIT:
        for pid, name in children(first.pid):
            copies.setdefault(pid, Copy(pid, name, now)) if pid not in copies else None
        if first_ended is None and first.poll() is not None:
            first_ended = now
        written = log.read_text("utf-8", "replace") if log.exists() else ""
        if "window opened" in written:
            took = now
            break
        over = [c.look(now) for c in copies.values()]
        # Nobody is left who could still show it.
        if first_ended is not None and now > first_ended + 1 and all(over):
            break
        time.sleep(0.004)
    told = []
    if took is None:
        told.append(f"first copy {first.pid}: " + ("still runs" if first_ended is None else f"ended after {first_ended:.3f} s with {first.returncode & 0xFFFFFFFF:#x}"))
        told += [c.tell() for c in copies.values()] or ["no second copy was seen"]
        told += [f"log: {line}" for line in written.splitlines()]
        told.append(f"vitro.lock: {lock_state(data / 'vitro.lock')}")
        told += windows_of({first.pid, *copies})
        told += [f"foreign library that ran: {p.name}" for p in folder.glob("*.ran")]
    subprocess.run(["taskkill", "/F", "/IM", "Vitro.exe"], capture_output=True)
    for c in copies.values():
        if c.handle:
            k32.WaitForSingleObject(c.handle, 5000)
            k32.CloseHandle(c.handle)
    first.wait()
    shutil.rmtree(folder, ignore_errors=True)
    return took, told


def main():
    program, report, count = pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(sys.argv[2]).resolve(), int(sys.argv[3])
    planted = None
    if len(sys.argv) > 4:
        planted = (pathlib.Path(sys.argv[4]).resolve(), foreign_names(Program(program.read_bytes())))
    report.parent.mkdir(parents=True, exist_ok=True)

    def say(text):
        print(text, flush=True)
        with report.open("a", encoding="utf-8") as out:
            out.write(text + "\n")

    k32.SetErrorMode(1)  # A program that cannot start ends at once instead of showing a message.
    times, missed = [], 0
    for n in range(1, count + 1):
        took, told = start(program, planted)
        if took is None:
            missed += 1
            say(f"start {n}: no window")
            for line in told[:40]:
                say(f"    {line}")
        else:
            times.append(took)
    if times:
        say(f"{count} starts{' among foreign libraries' if planted else ''}: window after {statistics.median(times):.2f} s as a rule, {max(times):.2f} s at most")
    say(f"starts without a window: {missed} of {count}")
    say(f"starts: {'PROBLEM' if missed else 'good'}")
    sys.exit(1 if missed else 0)


if __name__ == "__main__":
    main()
