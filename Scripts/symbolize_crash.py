# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Maps crash addresses from tester logs or Event Viewer to functions and source lines.

Input: text holding `Module.exe+0xOFFSET` tokens (the `| stack:` part of a panic or abort() log line), or
`--module NAME --offset 0xOFFSET` for an Event Viewer "Fault offset". The module is looked up in the release
layout of the build the tester ran, and its PDB is found by GUID next to it, under the cargo target folders
and in the symbols folders of CI releases. For a CI release pass its symbols folder, which holds the exes too:
  python Scripts/symbolize_crash.py --layout artifacts\\release-ci\\<version>\\symbols log.txt
"""

import argparse
import ctypes
import glob
import re
import sys
import uuid
from ctypes import wintypes as wt
from pathlib import Path

DEFAULT_LAYOUT = r"E:\BetterRecall\artifacts\release\layout"
DEFAULT_PDB_ROOTS = [r"J:\Agent\projects", r"E:\BetterRecall\artifacts", r"K:\cache\br-target"]
TOKEN = re.compile(r"([\w.\-]+\.(?:exe|dll))\+0x([0-9a-fA-F]+)")


def codeview(path):
    return codeview_of(Path(path).read_bytes())


def codeview_of(data):
    i = data.find(b"RSDS")
    if i < 0:
        return None
    guid = uuid.UUID(bytes_le=data[i + 4:i + 20])
    age = int.from_bytes(data[i + 20:i + 24], "little")
    name = data[i + 24:data.index(b"\0", i + 24)].decode(errors="replace")
    return guid, age, Path(name.replace("\\", "/")).name


def pdb_guid(path):
    with open(path, "rb") as f:
        head = f.read(56)
        if not head.startswith(b"Microsoft C/C++ MSF 7.00"):
            return None
        bs = int.from_bytes(head[32:36], "little")
        dir_size = int.from_bytes(head[44:48], "little")
        map_block = int.from_bytes(head[52:56], "little")
        f.seek(map_block * bs)
        blocks = [int.from_bytes(f.read(4), "little") for _ in range((dir_size + bs - 1) // bs)]
        d = b""
        for b in blocks:
            f.seek(b * bs)
            d += f.read(bs)
        n = int.from_bytes(d[0:4], "little")
        size0 = int.from_bytes(d[4:8], "little")
        off = 4 + 4 * n + 4 * ((size0 + bs - 1) // bs if size0 != 0xFFFFFFFF else 0)
        f.seek(int.from_bytes(d[off:off + 4], "little") * bs)
        s = f.read(28)
        return uuid.UUID(bytes_le=s[12:28])


def find_pdb(module_path, roots):
    cv = codeview(module_path)
    if not cv:
        return None
    guid, _, name = cv
    patterns = ["", "release-ci/*/symbols", "*/crt-static/release", "*/release", "cargo/crt-static/release",
                "*/*/crt-static/release"]
    candidates = [p for root in roots for pat in patterns for p in glob.glob(str(Path(root) / pat / name))]
    candidates.sort(key=lambda p: Path(p).stat().st_mtime, reverse=True)
    for p in candidates:
        try:
            if pdb_guid(p) == guid:
                return Path(p)
        except OSError:
            continue
    return None


class SymbolInfo(ctypes.Structure):
    _fields_ = [("SizeOfStruct", wt.ULONG), ("TypeIndex", wt.ULONG), ("Reserved", ctypes.c_uint64 * 2),
                ("Index", wt.ULONG), ("Size", wt.ULONG), ("ModBase", ctypes.c_uint64), ("Flags", wt.ULONG),
                ("Value", ctypes.c_uint64), ("Address", ctypes.c_uint64), ("Register", wt.ULONG),
                ("Scope", wt.ULONG), ("Tag", wt.ULONG), ("NameLen", wt.ULONG), ("MaxNameLen", wt.ULONG),
                ("Name", wt.WCHAR * 2000)]


class Line64(ctypes.Structure):
    _fields_ = [("SizeOfStruct", wt.DWORD), ("Key", ctypes.c_void_p), ("LineNumber", wt.DWORD),
                ("FileName", wt.LPWSTR), ("Address", ctypes.c_uint64)]


class Symbolizer:
    def __init__(self):
        self.dh = ctypes.WinDLL("dbghelp.dll")
        self.proc = wt.HANDLE(0x4252)
        self.dh.SymSetOptions(0x2 | 0x10 | 0x40)
        self.dh.SymInitializeW.argtypes = [wt.HANDLE, wt.LPCWSTR, wt.BOOL]
        self.dh.SymLoadModuleExW.restype = ctypes.c_uint64
        self.dh.SymLoadModuleExW.argtypes = [wt.HANDLE, wt.HANDLE, wt.LPCWSTR, wt.LPCWSTR, ctypes.c_uint64,
                                             wt.DWORD, ctypes.c_void_p, wt.DWORD]
        self.bases = {}
        self.next_base = 0x140000000
        self.inited = False

    def load(self, module_path, pdb_path):
        key = Path(module_path).name.lower()
        if key in self.bases:
            return self.bases[key]
        search = str(pdb_path.parent) if pdb_path else None
        if not self.inited:
            if not self.dh.SymInitializeW(self.proc, search, False):
                raise OSError("SymInitialize failed")
            self.inited = True
        elif search:
            self.dh.SymSetSearchPathW(self.proc, search)
        base = self.next_base
        self.next_base += 0x100000000
        if not self.dh.SymLoadModuleExW(self.proc, None, str(module_path), None, base, 0, None, 0):
            raise OSError(f"SymLoadModuleEx failed for {module_path}")
        self.bases[key] = base
        return base

    def lookup(self, base, offset):
        addr = ctypes.c_uint64(base + offset)
        s = SymbolInfo()
        s.SizeOfStruct = ctypes.sizeof(SymbolInfo) - 2000 * 2
        s.MaxNameLen = 2000
        disp = ctypes.c_uint64()
        found = self.dh.SymFromAddrW(self.proc, addr, ctypes.byref(disp), ctypes.byref(s))
        name = f"{s.Name}+0x{disp.value:x}" if found else "?"
        ln = Line64()
        ln.SizeOfStruct = ctypes.sizeof(Line64)
        d32 = wt.DWORD()
        where = f"{ln.FileName}:{ln.LineNumber}" if self.dh.SymGetLineFromAddrW64(self.proc, addr, ctypes.byref(d32), ctypes.byref(ln)) else ""
        return name, where


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("input", nargs="?", help="log file or text with Module+0xOFFSET tokens; '-' or empty reads stdin")
    ap.add_argument("--module", help="module name for a single Event Viewer fault offset")
    ap.add_argument("--offset", help="hex fault offset for --module")
    ap.add_argument("--layout", default=DEFAULT_LAYOUT, help="release layout of the build the tester ran")
    ap.add_argument("--pdb-root", action="append", help="folders searched for PDBs (default: cargo target folders)")
    a = ap.parse_args()

    if a.module and a.offset:
        tokens = [(a.module, int(a.offset, 16))]
    else:
        src = a.input
        if src and Path(src).is_file():
            text = Path(src).read_text(encoding="utf-8", errors="replace")
        elif src and src != "-":
            text = src
        else:
            text = sys.stdin.read()
        tokens = [(m.group(1), int(m.group(2), 16)) for m in TOKEN.finditer(text)]
    if not tokens:
        sys.exit("no Module+0xOFFSET tokens found")

    layout = Path(a.layout)
    roots = a.pdb_root or DEFAULT_PDB_ROOTS
    sym = Symbolizer()
    cache = {}
    for i, (module, offset) in enumerate(tokens):
        key = module.lower()
        if key not in cache:
            hits = [p for p in layout.rglob("*") if p.name.lower() == key]
            pdb = find_pdb(hits[0], [str(hits[0].parent), *roots]) if hits else None
            base = None
            if hits and pdb:
                try:
                    base = sym.load(hits[0], pdb)
                except OSError as e:
                    print(f"  {module}: {e}", file=sys.stderr)
            cache[key] = base
            if not hits:
                print(f"  {module}: not in {layout}", file=sys.stderr)
            elif not pdb:
                print(f"  {module}: no matching PDB under {', '.join(roots)}", file=sys.stderr)
        base = cache[key]
        if base is None:
            print(f"#{i:<2} {module}+0x{offset:x}")
            continue
        name, where = sym.lookup(base, offset)
        print(f"#{i:<2} {module}+0x{offset:x}  {name}  {where}")


if __name__ == "__main__":
    main()
