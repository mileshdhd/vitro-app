"""Collects the licences of the libraries inside Vitro.exe into one text.

Usage: licenses.py <report>

Only what ends up in the program counts: no build tools and no macros. Libraries with the same text
share it. A library that brings no text of its own is named with the licence that it declares.
"""
import collections
import json
import pathlib
import re
import subprocess
import sys

TARGET = "x86_64-pc-windows-msvc"
NAMES = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense|ofl)", re.I)
# Folders of a library that hold parts with a licence of their own. Beside fonts every text is one.
DEEPER = ("", "fonts", "assets", "LICENSES", "licenses", "license")

meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET], check=True, capture_output=True).stdout)
packages = {p["id"]: p for p in meta["packages"]}
links = {n["id"]: n for n in meta["resolve"]["nodes"]}


def is_macro(package):
    return any("proc-macro" in t["kind"] for t in package["targets"])


ours = set(meta["workspace_members"])
seen, todo = set(), [i for i in ours if packages[i]["name"] == "vitro"]
while todo:
    this = todo.pop()
    if this in seen or is_macro(packages[this]):
        continue
    seen.add(this)
    todo += [d["pkg"] for d in links[this]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]

texts, bare = collections.defaultdict(list), []
for package in sorted((packages[i] for i in seen - ours), key=lambda p: (p["name"], p["version"])):
    name = f"{package['name']} {package['version']}"
    home = pathlib.Path(package["manifest_path"]).parent
    files = {f for d in DEEPER for f in (home / d).glob("*") if f.is_file() and (NAMES.match(f.name) or (d == "fonts" and f.suffix == ".txt"))}
    if package["license_file"]:
        files.add(home / package["license_file"])
    for file in sorted(files):
        text = "\n".join(line.rstrip() for line in file.read_text("utf-8", "replace").strip().splitlines())
        texts[text].append(name)
    if not files:
        bare.append(f"{name}: {package['license']}, {package['repository'] or 'https://crates.io/crates/' + package['name']}")

out = pathlib.Path(sys.argv[1])
line = "=" * 100
parts = [f"Vitro.exe contains {len(seen - ours)} libraries of other people. These are their licences.\n"]
parts += [f"{line}\n{', '.join(dict.fromkeys(names))}\n{line}\n\n{text}\n" for text, names in sorted(texts.items(), key=lambda t: t[1])]
if bare:
    parts.append(f"{line}\nLibraries that name their licence without a text\n{line}\n\n" + "\n".join(bare) + "\n")
# Windows Notepad of any age reads this form.
out.write_text("\n".join(parts), "utf-8-sig", newline="\r\n")
print(f"{len(seen - ours)} libraries, {len(texts)} texts, {len(bare)} without a text, {out.stat().st_size} bytes")
