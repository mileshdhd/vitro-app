"""Lays foreign libraries beside Vitro.exe and looks whether Windows ever runs one of them as Vitro.

Usage: planted.py <Vitro.exe> <planted.dll> <report> <how many starts>

A folder with downloads is a usual place for Vitro.exe, and files of other people land there. Windows
loads the libraries that a program is linked to before the program itself can say where to look, and
it loads several at a time: with 0.11.1 a foreign one won in about one start of a hundred. Therefore
the program has to be linked to nothing but the libraries that Windows keeps ready and never looks
for, and it has to start many times among foreign ones with the names of all the libraries it uses.
The same check runs on a copy of the program without its protection: it has to fail there, otherwise
the check itself sees nothing. The last line of the report is "foreign libraries: kept out" or
"foreign libraries: PROBLEM".
"""
import ctypes
import pathlib
import shutil
import struct
import sys
import tempfile
from ctypes import wintypes as w

import starts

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


def known_libraries():
    """The libraries that Windows keeps ready: a program gets these, whatever lies beside it."""

    class Text(ctypes.Structure):
        _fields_ = [("length", w.USHORT), ("room", w.USHORT), ("text", ctypes.c_void_p)]

    class Attributes(ctypes.Structure):
        _fields_ = [("size", w.ULONG), ("root", w.HANDLE), ("name", ctypes.POINTER(Text)), ("flags", w.ULONG), ("security", w.LPVOID), ("quality", w.LPVOID)]

    nt = ctypes.WinDLL("ntdll")
    path = ctypes.create_unicode_buffer("\\KnownDlls")
    name = Text(2 * len(path.value), 2 * len(path), ctypes.addressof(path))
    which = Attributes(ctypes.sizeof(Attributes), None, ctypes.pointer(name), 0, None, None)
    folder, context, used = w.HANDLE(), w.ULONG(), w.ULONG()
    if nt.NtOpenDirectoryObject(ctypes.byref(folder), 1, ctypes.byref(which)):
        return set()
    found, room = set(), ctypes.create_string_buffer(65536)
    # One entry at a time: two texts, the name and the kind.
    while nt.NtQueryDirectoryObject(folder, room, len(room), True, False, ctypes.byref(context), ctypes.byref(used)) == 0:
        entry = Text.from_buffer(room)
        found.add(ctypes.wstring_at(entry.text, entry.length // 2).lower())
    ctypes.WinDLL("kernel32").CloseHandle(folder)
    return found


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

program, known = Program(exe.read_bytes()), known_libraries()
flags, linked = program.u16(program.flags_at()), program.linked()
searched = [n for n in linked if n not in known and not n.startswith("api-ms-")]
say(f"{exe.name} is linked to {len(linked)} libraries, flags for them: {flags:#x}, {len(program.delayed())} more come later")
say(f"Windows keeps {len(known)} libraries ready; linked to others, which it looks for: {', '.join(searched) or 'none'}")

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
good = not missed and not ran and not searched and alone.took and alone.loaded and known and seen and flags == SYSTEM32_ONLY
say(f"foreign libraries: {'kept out' if good else 'PROBLEM'}")
sys.exit(0 if good else 1)
