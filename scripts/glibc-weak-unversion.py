#!/usr/bin/env python3
"""Drop the glibc version from weak symbols that are newer than the oldest system we install on.

    scripts/glibc-weak-unversion.py 2.34 FILE...

Rust's standard library uses some glibc functions only when the system has them (weak symbols, such as
pidfd_spawnp of glibc 2.39). Linked on a new system they still carry their version, and an older glibc's
loader then prints "weak version `GLIBC_2.39' not found" at every start (19/11/2026, Ubuntu 22.04), although
the program runs. Here such a symbol loses its version (it binds to whatever the system has, or stays
null), and the version it no longer needs leaves the file's list of needs. Strong symbols are never
touched: scripts/check-glibc.sh fails the build for those.
"""
import struct
import sys

SHT_DYNSYM, SHT_GNU_VERNEED, SHT_GNU_VERSYM = 11, 0x6FFFFFFE, 0x6FFFFFFF
STB_WEAK, SHN_UNDEF, VER_NDX_GLOBAL = 2, 0, 1


def version_key(name):
    return tuple(int(p) for p in name.split("_", 1)[1].split("."))


def fix(path, max_version):
    data = bytearray(open(path, "rb").read())
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise SystemExit(f"{path}: not a 64-bit little-endian ELF file")
    shoff, = struct.unpack_from("<Q", data, 0x28)
    shentsize, shnum, _ = struct.unpack_from("<HHH", data, 0x3A)
    sections = []
    for i in range(shnum):
        name, kind, flags, addr, off, size, link, info, align, entsize = struct.unpack_from(
            "<IIQQQQIIQQ", data, shoff + i * shentsize)
        sections.append(dict(kind=kind, off=off, size=size, link=link, entsize=entsize))

    def find(kind):
        return next((s for s in sections if s["kind"] == kind), None)

    dynsym, verneed, versym = find(SHT_DYNSYM), find(SHT_GNU_VERNEED), find(SHT_GNU_VERSYM)
    if not (dynsym and verneed and versym):
        return []
    dynstr = sections[dynsym["link"]]

    def string(off):
        start = dynstr["off"] + off
        return data[start:data.index(b"\0", start)].decode()

    # Which version indexes are too new, and where their entries are.
    too_new = {}  # index -> (verneed offset, previous aux offset or None, aux offset, name)
    vn = verneed["off"]
    while True:
        vn_version, vn_cnt, vn_file, vn_aux, vn_next = struct.unpack_from("<HHIII", data, vn)
        aux, prev = vn + vn_aux, None
        for _ in range(vn_cnt):
            hash_, flags, other, name, nxt = struct.unpack_from("<IHHII", data, aux)
            vname = string(name)
            if vname.startswith("GLIBC_2.") and version_key(vname) > max_version:
                too_new[other] = (vn, prev, aux, vname)
            prev = aux
            if nxt == 0:
                break
            aux += nxt
        if vn_next == 0:
            break
        vn += vn_next

    # Each too-new version may be dropped only if every symbol needing it is weak and undefined.
    count = dynsym["size"] // dynsym["entsize"]
    users = {i: [] for i in too_new}
    for n in range(count):
        ver, = struct.unpack_from("<H", data, versym["off"] + 2 * n)
        index = ver & 0x7FFF
        if index in too_new:
            st_name, st_info, st_other, st_shndx = struct.unpack_from("<IBBH", data, dynsym["off"] + n * dynsym["entsize"])
            users[index].append((n, string(st_name), st_info >> 4 == STB_WEAK and st_shndx == SHN_UNDEF))
    changed = []
    # Unlink from the end of each chain first, so earlier offsets stay right.
    for index in sorted(too_new, key=lambda i: -too_new[i][2]):
        vn, prev, aux, vname = too_new[index]
        if not all(weak for _, _, weak in users[index]):
            continue  # a strong need: left for check-glibc.sh to report
        for n, sym, _ in users[index]:
            struct.pack_into("<H", data, versym["off"] + 2 * n, VER_NDX_GLOBAL)
            changed.append(f"{sym}@{vname}")
        _, _, _, _, nxt = struct.unpack_from("<IHHII", data, aux)
        vn_version, vn_cnt, vn_file, vn_aux, vn_next = struct.unpack_from("<HHIII", data, vn)
        if prev is None:
            vn_aux = vn_aux + nxt if nxt else vn_aux  # the first entry: the list now starts at the next one
        else:
            p_hash, p_flags, p_other, p_name, p_next = struct.unpack_from("<IHHII", data, prev)
            struct.pack_into("<IHHII", data, prev, p_hash, p_flags, p_other, p_name, p_next + nxt if nxt else 0)
        struct.pack_into("<HHIII", data, vn, vn_version, vn_cnt - 1, vn_file, vn_aux, vn_next)
    if changed:
        open(path, "wb").write(data)
    return changed


def main():
    max_version = tuple(int(p) for p in sys.argv[1].split("."))
    for path in sys.argv[2:]:
        for what in fix(path, max_version):
            print(f"  unversioned weak {what}  {path.rsplit('/', 1)[-1]}")


if __name__ == "__main__":
    main()
