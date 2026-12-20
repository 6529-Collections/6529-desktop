#!/usr/bin/env python3
"""Mach-O facts for the macOS packaging. Standard library only; run with
`python3 -I`. It reads the files' headers itself, so it runs anywhere (the
build Mac, a Linux or Windows machine, CI) and needs neither otool nor lipo.

Commands:

  check <dir> <macOS version>
      Every Mach-O file under <dir>, thin or universal (the set `file` calls
      Mach-O, which 6529-core's sign-desktop.yml signs), with each slice's
      minimum macOS: the highest of its LC_BUILD_VERSION (platform macOS)
      and LC_VERSION_MIN_MACOSX records. Prints
      "<newest minimum>  <cpu>=<minimum>,...  <path>" per file. Fails when a
      slice declares a newer macOS than <macOS version>, has no macOS
      minimum, is built for another platform only, or cannot be read; when a
      universal file's slice is not a thin Mach-O; when a folder cannot be
      read; and when <dir> holds no Mach-O file at all.
  self-test
      Checks the reader against Mach-O files it builds in memory, malformed
      ones included.
"""
import io
import os
import struct
import sys

CPU = {
    0x00000007: "i386",
    0x01000007: "x86_64",
    0x0000000C: "arm",
    0x0100000C: "arm64",
    0x0200000C: "arm64_32",
}
LC_VERSION_MIN_MACOSX = 0x24  # version_min_command: 16 bytes
LC_BUILD_VERSION = 0x32  # build_version_command: 24 bytes (+ tools)
PLATFORM_MACOS = 1
FAT_MAGIC, FAT_MAGIC_64 = 0xCAFEBABE, 0xCAFEBABF
THIN_MAGICS = (0xFEEDFACE, 0xFEEDFACF)


class NotMachO(Exception):
    pass


def die(msg):
    print(f"macho.py: {msg}", file=sys.stderr)
    sys.exit(1)


def read_at(fh, offset, size, file_size):
    if offset < 0 or size < 0 or offset + size > file_size:
        raise ValueError(f"{size} bytes at {offset} run past the end ({file_size} bytes)")
    fh.seek(offset)
    data = fh.read(size)
    if len(data) != size:
        raise ValueError(f"truncated at {offset}+{size}")
    return data


def version_text(v):
    """The nibble-packed X.Y.Z of a load command."""
    return f"{v >> 16}.{(v >> 8) & 0xFF}.{v & 0xFF}"


def version_key(text):
    parts = [int(p) for p in text.split(".")]
    return tuple((parts + [0, 0, 0])[:3])


def thin_slice(fh, offset, file_size):
    """(cputype, macOS minimum or None, other platforms) of the thin Mach-O at
    offset. The minimum is the highest macOS record (a file built for macOS
    and Mac Catalyst carries two LC_BUILD_VERSION records)."""
    head = read_at(fh, offset, 4, file_size)
    if struct.unpack("<I", head)[0] in THIN_MAGICS:
        end = "<"
    elif struct.unpack(">I", head)[0] in THIN_MAGICS:
        end = ">"
    else:
        raise NotMachO()
    is64 = struct.unpack(end + "I", head)[0] == 0xFEEDFACF
    cputype, _sub, _ftype, ncmds, sizeofcmds = struct.unpack(end + "iiIII", read_at(fh, offset + 4, 20, file_size))
    cmds = read_at(fh, offset + (32 if is64 else 28), sizeofcmds, file_size)
    minimum, others, p = None, set(), 0
    for _ in range(ncmds):
        if p + 8 > len(cmds):
            raise ValueError("more load commands than their size holds")
        cmd, cmdsize = struct.unpack_from(end + "II", cmds, p)
        if cmdsize < 8 or p + cmdsize > len(cmds):
            raise ValueError(f"a load command of {cmdsize} bytes at {p} runs past the header")
        found = None
        if cmd == LC_BUILD_VERSION:
            if cmdsize < 24:
                raise ValueError(f"LC_BUILD_VERSION of {cmdsize} bytes (24 needed)")
            platform, minos = struct.unpack_from(end + "II", cmds, p + 8)
            if platform == PLATFORM_MACOS:
                found = version_text(minos)
            else:
                others.add(platform)
        elif cmd == LC_VERSION_MIN_MACOSX:
            if cmdsize < 16:
                raise ValueError(f"LC_VERSION_MIN_MACOSX of {cmdsize} bytes (16 needed)")
            (version,) = struct.unpack_from(end + "I", cmds, p + 8)
            found = version_text(version)
        if found and (minimum is None or version_key(found) > version_key(minimum)):
            minimum = found
        p += cmdsize
    return cputype & 0xFFFFFFFF, minimum, others


def cpu_name(cputype):
    return CPU.get(cputype, hex(cputype))


def is_thin_magic(head):
    return struct.unpack("<I", head)[0] in THIN_MAGICS or struct.unpack(">I", head)[0] in THIN_MAGICS


def slices(path):
    """Every slice of a Mach-O file as (cpu, minimum, other platforms);
    NotMachO for any other file; ValueError for a malformed Mach-O file."""
    with open(path, "rb") as fh:
        file_size = os.fstat(fh.fileno()).st_size
        head = fh.read(8)
        if len(head) < 4:
            raise NotMachO()
        (magic,) = struct.unpack(">I", head[:4])
        if is_thin_magic(head[:4]):
            if file_size < 28:
                raise ValueError(f"a Mach-O header needs 28 bytes, the file has {file_size}")
            cputype, minimum, others = thin_slice(fh, 0, file_size)
            return [(cpu_name(cputype), minimum, others)]
        if magic not in (FAT_MAGIC, FAT_MAGIC_64):
            raise NotMachO()
        if len(head) < 8:
            raise ValueError("a universal header needs 8 bytes")
        (nfat,) = struct.unpack(">I", head[4:])
        # Java class files share 0xCAFEBABE; their next word (the class
        # version, 45 or more) is never a plausible slice count. Fat64 has
        # no such twin.
        if magic == FAT_MAGIC and nfat >= 20:
            raise NotMachO()
        if not 0 < nfat < 20:
            raise ValueError(f"a universal header with {nfat} slices")
        size = 32 if magic == FAT_MAGIC_64 else 20
        out, offsets = [], set()
        for i in range(nfat):
            entry = read_at(fh, 8 + i * size, size, file_size)
            declared = struct.unpack_from(">I", entry, 0)[0]
            offset = struct.unpack_from(">Q" if magic == FAT_MAGIC_64 else ">I", entry, 8)[0]
            if offset in offsets:
                raise ValueError(f"slice {i} repeats offset {offset}")
            offsets.add(offset)
            try:
                cputype, minimum, others = thin_slice(fh, offset, file_size)
            except NotMachO:
                raise ValueError(f"slice {i} at {offset} is not a thin Mach-O") from None
            if cputype != declared:
                raise ValueError(f"slice {i} is listed as {cpu_name(declared)} but holds {cpu_name(cputype)}")
            out.append((cpu_name(cputype), minimum, others))
        return out


def slice_text(cpu, minimum):
    return f"{cpu}={minimum or '?'}"


def check(root, limit):
    want = version_key(limit)
    bad, lines = [], []

    def unreadable_folder(err):
        bad.append(f"{err.filename}: unreadable folder ({err.strerror})")

    for dirpath, dirnames, filenames in os.walk(root, onerror=unreadable_folder):
        dirnames.sort()
        for name in sorted(filenames):
            path = os.path.join(dirpath, name)
            if os.path.islink(path) or not os.path.isfile(path):
                continue
            rel = os.path.relpath(path, root).replace(os.sep, "/")
            try:
                found = slices(path)
            except NotMachO:
                continue
            except OSError as e:
                bad.append(f"{rel}: unreadable file ({e.strerror})")
                continue
            except (ValueError, struct.error) as e:
                bad.append(f"{rel}: unreadable Mach-O ({e})")
                continue
            newest = "0.0.0"
            for cpu, minimum, others in found:
                if minimum is None and others:
                    bad.append(f"{rel} ({cpu}): built for platform {','.join(map(str, sorted(others)))}, not macOS")
                elif minimum is None:
                    bad.append(f"{rel} ({cpu}): no minimum macOS in its load commands")
                elif version_key(minimum) > want:
                    bad.append(f"{rel} ({cpu}): needs macOS {minimum}, above {limit}")
                if minimum and version_key(minimum) > version_key(newest):
                    newest = minimum
            lines.append(f"{newest}  {','.join(slice_text(c, m) for c, m, _ in found)}  {rel}")
    if not lines and not bad:
        bad.append(f"no Mach-O files under {root}")
    if lines:
        print("\n".join(lines))
    for b in bad:
        print(f"REFUSED {b}")
    return 1 if bad else 0


# ----------------------------------------------------------------- tests --

def build_thin(cpu, cmds, end="<", is64=True, sizes=None):
    """A thin Mach-O: header plus the given (cmd, payload) load commands;
    sizes, if given, overrides each command's cmdsize."""
    body = b""
    for i, (c, pl) in enumerate(cmds):
        size = sizes[i] if sizes else 8 + len(pl)
        body += struct.pack(end + "II", c, size) + pl
    magic = 0xFEEDFACF if is64 else 0xFEEDFACE
    head = struct.pack(end + "IiiIIII", magic, cpu, 0, 2, len(cmds), len(body), 0)
    if is64:
        head += struct.pack(end + "I", 0)
    return head + body + b"\0" * 64


def build_version(minos, platform=PLATFORM_MACOS, end="<"):
    major, minor = (int(x) for x in minos.split(".")[:2])
    return (LC_BUILD_VERSION, struct.pack(end + "IIII", platform, (major << 16) | (minor << 8), 15 << 16, 0))


def version_min(version, end="<"):
    major, minor = (int(x) for x in version.split(".")[:2])
    return (LC_VERSION_MIN_MACOSX, struct.pack(end + "II", (major << 16) | (minor << 8), 15 << 16))


def build_fat(parts, fat64=False, offsets=None):
    """A universal file; offsets, if given, overrides each slice's offset in
    the header (the slices are still written at their aligned places)."""
    size = 32 if fat64 else 20
    offset, entries, blobs = 4096, [], []
    for i, (cpu, blob) in enumerate(parts):
        declared = offsets[i] if offsets else offset
        if fat64:
            entries.append(struct.pack(">iiQQII", cpu, 0, declared, len(blob), 12, 0))
        else:
            entries.append(struct.pack(">iiIII", cpu, 0, declared, len(blob), 12))
        blobs.append((offset, blob))
        offset += (len(blob) + 4095) // 4096 * 4096
    out = io.BytesIO()
    out.write(struct.pack(">II", FAT_MAGIC_64 if fat64 else FAT_MAGIC, len(parts)))
    for e in entries:
        out.write(e)
    assert out.tell() <= 4096 and len(entries[0]) == size
    for off, blob in blobs:
        out.seek(off)
        out.write(blob)
    return out.getvalue()


def run_check(files, limit):
    """check() over a folder holding files ({path: bytes}): (exit, output)."""
    import tempfile
    with tempfile.TemporaryDirectory() as d:
        for rel, data in files.items():
            os.makedirs(os.path.dirname(os.path.join(d, rel)) or d, exist_ok=True)
            with open(os.path.join(d, rel), "wb") as fh:
                fh.write(data)
        quiet = io.StringIO()
        stdout, sys.stdout = sys.stdout, quiet
        try:
            rc = check(d, limit)
        finally:
            sys.stdout = stdout
        return rc, quiet.getvalue()


def self_test():
    import tempfile
    x64, arm64 = 0x01000007, 0x0100000C
    thin_x = build_thin(x64, [(0x19, b"\0" * 64), build_version("13.5")])
    thin_a = build_thin(arm64, [version_min("11.0")])
    good = {
        "MacOS/app": build_fat([(x64, thin_x), (arm64, thin_a)]),
        "Resources/fat64": build_fat([(x64, thin_x), (arm64, thin_a)], fat64=True),
        "Resources/lib/addon.node": thin_a,
        "Resources/lib/big-endian": build_thin(0x12, [version_min("10.4", ">")], end=">", is64=False),
        "Resources/Hello.class": struct.pack(">II", FAT_MAGIC, 0x34) + b"\0" * 32,
        "Resources/readme.txt": b"plain text, not Mach-O\n",
        "Resources/tiny": b"\xcf\xfa",
    }
    with tempfile.TemporaryDirectory() as d:
        for rel, data in good.items():
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            with open(os.path.join(d, rel), "wb") as fh:
                fh.write(data)
        assert slices(os.path.join(d, "MacOS/app")) == [("x86_64", "13.5.0", set()), ("arm64", "11.0.0", set())]
        assert slices(os.path.join(d, "Resources/fat64")) == slices(os.path.join(d, "MacOS/app"))
        assert slices(os.path.join(d, "Resources/lib/big-endian")) == [("0x12", "10.4.0", set())]
        for rel in ("Resources/Hello.class", "Resources/readme.txt", "Resources/tiny"):
            try:
                slices(os.path.join(d, rel))
                raise AssertionError(f"{rel} read as Mach-O")
            except NotMachO:
                pass

    rc, out = run_check(good, "13.5")
    assert rc == 0 and "13.5.0  x86_64=13.5.0,arm64=11.0.0  MacOS/app" in out, out
    assert run_check(good, "13.5.0")[0] == 0
    rc, out = run_check(good, "13.4")
    assert rc == 1 and "REFUSED MacOS/app (x86_64): needs macOS 13.5.0, above 13.4" in out, out

    def refused(files, why, limit="14.0"):
        rc, out = run_check(files, limit)
        assert rc == 1 and why in out, (why, out)

    # Another platform only; no minimum at all.
    refused({"ios": build_thin(arm64, [build_version("12.0", platform=2)])}, "built for platform 2, not macOS")
    refused({"none": build_thin(arm64, [(0x19, b"\0" * 64)])}, "no minimum macOS")
    # Several records: the highest macOS one counts; a Mac Catalyst record
    # beside a macOS one is not a refusal.
    rc, out = run_check({"two": build_thin(arm64, [version_min("11.0"), build_version("13.5")])}, "13.4")
    assert rc == 1 and "two (arm64): needs macOS 13.5.0" in out, out
    rc, out = run_check({"zippered": build_thin(arm64, [build_version("12.0"), build_version("15.0", platform=6)])}, "13.5")
    assert rc == 0 and "12.0.0  arm64=12.0.0  zippered" in out, out
    # Malformed files are refused as unreadable, never skipped.
    refused({"fat": build_fat([(x64, thin_x), (arm64, thin_a)], offsets=[0, 8192])},
            "fat: unreadable Mach-O (slice 0 at 0 is not a thin Mach-O)")
    refused({"nested": build_fat([(x64, build_fat([(x64, thin_x)]))])}, "slice 0 at 4096 is not a thin Mach-O")
    refused({"past-end": build_fat([(x64, thin_x)], offsets=[1 << 30])}, "unreadable Mach-O")
    refused({"cut": build_thin(x64, [build_version("13.5")])[:40]}, "unreadable Mach-O")
    refused({"small-cmd": build_thin(x64, [build_version("13.5")], sizes=[4])}, "runs past the header")
    refused({"overrun": build_thin(x64, [build_version("13.5")], sizes=[4000])}, "runs past the header")
    refused({"short-build": build_thin(x64, [(LC_BUILD_VERSION, struct.pack("<II", 1, 13 << 16))])},
            "LC_BUILD_VERSION of 16 bytes")
    refused({"short-min": build_thin(x64, [(LC_VERSION_MIN_MACOSX, struct.pack("<I", 11 << 16))])},
            "LC_VERSION_MIN_MACOSX of 12 bytes")
    refused({"short-thin": struct.pack("<I", 0xFEEDFACF) + bytes(2)}, "a Mach-O header needs 28 bytes")
    refused({"short-fat": struct.pack(">I", FAT_MAGIC_64) + bytes(1)}, "a universal header needs 8 bytes")
    refused({"no-slices": struct.pack(">II", FAT_MAGIC, 0) + bytes(32)}, "a universal header with 0 slices")
    refused({"fat64-many": struct.pack(">II", FAT_MAGIC_64, 25) + bytes(32)}, "a universal header with 25 slices")
    refused({"mislabelled": build_fat([(arm64, thin_x)])}, "slice 0 is listed as arm64 but holds x86_64")
    refused({"repeated": build_fat([(x64, thin_x), (x64, thin_x)], offsets=[4096, 4096])}, "slice 1 repeats offset 4096")
    # No Mach-O file at all, and a folder that cannot be read.
    refused({"readme.txt": b"text\n"}, "no Mach-O files under")
    quiet = io.StringIO()
    stdout, sys.stdout = sys.stdout, quiet
    try:
        with tempfile.TemporaryDirectory() as d:
            assert check(os.path.join(d, "missing"), "13.5") == 1
    finally:
        sys.stdout = stdout
    assert "unreadable folder" in quiet.getvalue(), quiet.getvalue()
    print("macho.py self-test: ok")
    return 0


def main(argv):
    if argv[:1] == ["self-test"] and len(argv) == 1:
        return self_test()
    if argv[:1] == ["check"] and len(argv) == 3:
        try:
            version_key(argv[2])
        except ValueError:
            die(f"bad macOS version {argv[2]!r}")
        if not os.path.isdir(argv[1]):
            die(f"no folder {argv[1]}")
        return check(argv[1], argv[2])
    die("usage: macho.py check <dir> <macOS version> | self-test")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
