"""Lays foreign libraries beside Vitro.exe and looks whether Windows runs one of them as Vitro.

Usage: planted.py <Vitro.exe> <planted.dll> <report>

A folder with downloads is a usual place for Vitro.exe, and files of other people land there. The
same check runs on a copy of the program without the flag of the linker: it has to fail there,
otherwise the check itself sees nothing.
"""
import ctypes
import pathlib
import shutil
import struct
import subprocess
import sys
import tempfile
import time

# Asked for by name while the program runs: the graphics, the system's dialogs, the window.
AT_RUN_TIME = """
    comctl32 comdlg32 d3d10warp d3d11 d3d12 d3d12core d3dcompiler_47 dcomp dwmapi dxcompiler dxcore dxgi dxil
    imm32 msctf ncrypt nvapi64 opengl32 profapi propsys sas shcore shell32 textinputframework uiautomationcore uxtheme
    version vulkan-1 windowscodecs winmm wintypes wldp
""".split()
SYSTEM32_ONLY = 0x800


class Program:
    """The few parts of a 64-bit Windows program that matter here."""

    def __init__(self, data):
        self.data = bytearray(data)
        self.pe = self.u32(0x3C)
        first = self.pe + 24 + self.u16(self.pe + 20)
        rows = [struct.unpack_from("<IIII", self.data, first + 40 * n + 8) for n in range(self.u16(self.pe + 6))]
        self.sections = [(rva, max(size, raw), at) for size, rva, raw, at in rows]

    def u16(self, at):
        return struct.unpack_from("<H", self.data, at)[0]

    def u32(self, at):
        return struct.unpack_from("<I", self.data, at)[0]

    def offset(self, rva):
        for start, size, at in self.sections:
            if start <= rva < start + size:
                return rva - start + at
        raise ValueError(f"no section holds {rva:#x}")

    def directory(self, index):
        return self.offset(self.u32(self.pe + 24 + 112 + 8 * index))

    def imports(self):
        at, names = self.directory(1), []
        while self.u32(at + 12):
            name = self.offset(self.u32(at + 12))
            names.append(self.data[name : self.data.index(0, name)].decode("ascii").lower())
            at += 20
        return names

    def flags_at(self):
        return self.directory(10) + 0x4E


def attempt(name, program, names, planted, seconds=60):
    """Starts the program among foreign libraries: (its window opened, the libraries that ran)."""
    folder = pathlib.Path(tempfile.mkdtemp(prefix="vitro-planted-"))
    exe, log = folder / "Vitro.exe", folder / "data" / "vitro.log"
    exe.write_bytes(program.data)
    for library in names:
        shutil.copy(planted, folder / library)
    run = subprocess.Popen([exe, "--data-dir", folder / "data"], cwd=folder)
    # Without OpenGL the program ends and a second copy of it shows the window: the log knows about both.
    written, until = "", time.time() + seconds
    while time.time() < until and not run.poll() and "window opened" not in written and "shown with wgpu" not in written:
        time.sleep(0.5)
        written = log.read_text("utf-8", "replace") if log.exists() else ""
    opened = "window opened" in written
    if opened:
        time.sleep(15 if seconds == 60 else 3)  # The libraries that come only with the first pictures.
    ended = run.poll()
    ran = sorted(p.name for p in folder.glob("*.ran"))
    subprocess.run(["taskkill", "/F", "/IM", exe.name], capture_output=True)
    code = "still running" if ended is None else f"ended with {ended & 0xFFFFFFFF:#x}"
    say(f"{name}: window {'opened' if opened else 'not opened'}, first process {code}, foreign libraries that ran: {', '.join(ran) or 'none'}")
    if not opened:
        for line in written.splitlines()[-4:]:
            say(f"    {line}")
    return opened, ran


def blockers(program, names, planted):
    """The window does not open among these libraries: the ones that stop it, and all that ran in the search."""
    if len(names) == 1:
        return names, []
    half, stopping, ran = len(names) // 2, [], []
    for part in (names[:half], names[half:]):
        opened, more = attempt(f"among {len(part)}, {part[0]} to {part[-1]}", program, part, planted, seconds=20)
        ran += more
        if not opened:
            found, more = blockers(program, part, planted)
            stopping += found
            ran += more
    return stopping, ran


def say(text):
    print(text, flush=True)
    with report.open("a", encoding="utf-8") as out:
        out.write(text + "\n")


def foreign_names(program):
    """The libraries to lay beside it: the ones it is linked to and the ones it asks for."""
    return sorted({n for n in program.imports() if not n.startswith("api-ms-")} | {f"{n}.dll" for n in AT_RUN_TIME})


if __name__ == "__main__":
    exe, planted, report = (pathlib.Path(a).resolve() for a in sys.argv[1:4])
    report.parent.mkdir(parents=True, exist_ok=True)
    # A program that cannot start ends at once instead of showing a message; the ones started here inherit it.
    ctypes.windll.kernel32.SetErrorMode(1)
    program = Program(exe.read_bytes())
    linked = [n for n in program.imports() if not n.startswith("api-ms-")]
    names = foreign_names(program)
    flags = program.u16(program.flags_at())
    say(f"{exe.name} is linked to {len(linked)} libraries, flags for them: {flags:#x}")
    opened, ran = attempt("Vitro.exe among foreign libraries", program, names, planted)
    if not opened and not ran:
        # Windows itself may refuse one of them. Then the window has to open among all the others.
        stopping, ran = blockers(program, names, planted)
        say(f"the window does not open beside: {', '.join(stopping) or 'only all of them together'}")
        if stopping and len(stopping) < 4 and not set(stopping) & set(linked):
            opened, more = attempt("Vitro.exe among the others", program, [n for n in names if n not in stopping], planted)
            ran += more
    kept = opened and not ran
    struct.pack_into("<H", program.data, program.flags_at(), 0)
    opened, ran = attempt("the same without the flag", program, names, planted)
    seen = bool(ran) or not opened
    if not seen:
        say("the check itself sees nothing: a program without the flag did not fail")
    good = kept and seen and flags == SYSTEM32_ONLY
    say(f"foreign libraries: {'kept out' if good else 'PROBLEM'}")
    sys.exit(0 if good else 1)
