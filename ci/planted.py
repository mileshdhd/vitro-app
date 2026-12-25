"""Lays foreign libraries beside Vitro.exe and looks whether Windows ever runs one of them as Vitro.

Usage: planted.py <Vitro.exe> <planted.dll> <report> <how many starts>

A folder with downloads is a usual place for Vitro.exe, and files of other people land there. Windows
loads the libraries that a program is linked to before the program itself can say where to look, and
these libraries bring in others. With 0.11.1 foreign ones with four such names were loaded at every
start. Therefore the program has to be linked to nothing but the libraries that every program has from
the start, all others come later. It also has to start many times among foreign ones with the names of
all the libraries it uses. The same check runs on a copy of the program without its protection: it has
to fail there, otherwise the check itself sees nothing. The last line of the report is
"foreign libraries: kept out" or "foreign libraries: PROBLEM".
"""
import ctypes
import pathlib
import shutil
import struct
import sys
import tempfile

import starts

# Every program has them from the start, the third is only another name for a part of the first two.
FROM_THE_START = {"kernel32.dll", "ntdll.dll", "api-ms-win-core-synch-l1-2-0.dll"}

# Asked for by name while the program runs, on this computer or on others: the graphics, the system's
# dialogs, the window. The ones that are in use here are added to them.
AT_RUN_TIME = """
    comctl32 comdlg32 d3d10warp d3d11 d3d12 d3d12core d3dcompiler_47 dcomp dwmapi dxcompiler dxcore dxgi dxil glu32
    imm32 msasn1 msctf ncrypt nvapi64 opengl32 profapi propsys sas shcore shell32 textinputframework uiautomationcore
    uxtheme version vulkan-1 windowscodecs winmm wintypes wldp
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
        rva = self.u32(self.pe + 24 + 112 + 8 * index)
        return self.offset(rva) if rva else None

    def names(self, index, step, field):
        """The libraries in a table of imports: its entries have this size, the name is at this place."""
        at, names = self.directory(index), []
        while at and self.u32(at + field):
            name = self.offset(self.u32(at + field))
            names.append(self.data[name : self.data.index(0, name)].decode("ascii").lower())
            at += step
        return names

    def linked(self):
        """Loaded by Windows before the program runs."""
        return self.names(1, 20, 12)

    def delayed(self):
        """Loaded when the program uses them for the first time."""
        return self.names(13, 32, 4)

    def flags_at(self):
        return self.directory(10) + 0x4E

    def without_protection(self):
        """The same program without the flag of the linker and without the call that `main` begins with."""
        bare = Program(self.data)
        struct.pack_into("<H", bare.data, bare.flags_at(), 0)
        call, harmless = b"SetDefaultDllDirectories\0", b"GetCurrentProcessId"
        if call not in bare.data:
            raise SystemExit("the program does not restrict where libraries come from")
        bare.data = bare.data.replace(call, harmless.ljust(len(call), b"\0"))
        return bare


def lay(program, names):
    """A folder with the program and foreign libraries of these names."""
    folder = pathlib.Path(tempfile.mkdtemp(prefix="vitro-planted-"))
    exe = folder / "Vitro.exe"
    exe.write_bytes(program.data)
    for name in names:
        shutil.copy(planted, folder / name)
    return exe


def culprits(program, names):
    """The names that stop the program or run in it every time, found by halves."""
    start = starts.Start(lay(program, names))
    if start.took is not None and not start.ran:
        return []
    if len(names) == 1:
        return names
    half = len(names) // 2
    return culprits(program, names[:half]) + culprits(program, names[half:]) or [f"only together: {', '.join(names)}"]


def say(text):
    print(text, flush=True)
    with report.open("a", encoding="utf-8") as out:
        out.write(text + "\n")


exe, planted, report = (pathlib.Path(a).resolve() for a in sys.argv[1:4])
count = int(sys.argv[4])
report.parent.mkdir(parents=True, exist_ok=True)
# A program that cannot start ends at once instead of showing a message; the ones started here inherit it.
ctypes.windll.kernel32.SetErrorMode(1)

program = Program(exe.read_bytes())
flags, linked = program.u16(program.flags_at()), program.linked()
early = [n for n in linked if n not in FROM_THE_START]
say(f"{exe.name}: {len(program.delayed())} libraries come later, {len(linked)} at the start with the flags {flags:#x}")
say(f"at the start, but not on the list of those that may: {', '.join(early) or 'none'}")

alone = starts.Start(lay(program, []), stay=15)  # The libraries that come only with the first pictures.
names = sorted({*linked, *program.delayed(), *alone.loaded, *(f"{n}.dll" for n in AT_RUN_TIME)})
say(f"by itself: window {'opened' if alone.took else 'not opened'}, {len(alone.loaded)} libraries in use")

say(f"\n== {count} starts among {len(names)} foreign libraries")
missed, ran = starts.series(lay(program, names), count, say)
say(f"foreign libraries that ran: {', '.join(sorted(ran)) or 'none'}")
if missed + len(ran) and missed in (0, count):
    say(f"always: {', '.join(culprits(program, names)) or 'none of them'}")

bare = starts.Start(lay(program.without_protection(), names))
seen = bool(bare.ran) or bare.took is None
say(f"\n== The same without the protection\nwindow {'opened' if bare.took else 'not opened'}, foreign libraries that ran: {', '.join(bare.ran) or 'none'}")
if not seen:
    say("the check itself sees nothing: a program without protection did not fail")
good = not missed and not ran and not early and alone.took and alone.loaded and seen and flags == SYSTEM32_ONLY
say(f"foreign libraries: {'kept out' if good else 'PROBLEM'}")
sys.exit(0 if good else 1)
