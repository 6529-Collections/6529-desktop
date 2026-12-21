#!/usr/bin/env python3
"""Facts about a 6529 Desktop build for the signing workflow, and the checks
around it. Standard library only; run with `python3 -I`.

The signing workflow (6529-core `.github/workflows/sign-desktop.yml`) reads
`build-info.json` from the bundle it is given:

  windows.files  every Windows program file of the bundle, as
                 {path, sha256, size, role}; role "sign" is signed there,
                 role "vendor" (only node/node.exe) is checked and left
  macos.dmg      the unsigned disk image, {name, sha256, size}

Commands:

  windows <signing dir> --version V --identity dev|production --web <web dir> [--channel C]
      Lists <signing dir>/windows/** and writes <signing dir>/build-info.windows.json.
      windows/nsis/uninstall.exe (the installer's uninstaller) is required.
  macos <signing dir> --version V --identity dev|production [--web <web dir>] [--channel C]
      Lists <signing dir>/macos/<name>.dmg and writes <signing dir>/build-info.macos.json.
      --channel: the update channel the build follows (DESKTOP_UPDATE_CHANNEL,
      stable or test); required for production, recorded as update_channel.
  merge <windows facts> <macos facts> <out> [--allow-mismatch]
      One build-info.json for both, after checking they are one build.
  linux <build-info.json> <Linux inputs> [--allow-mismatch]
      Checks build-linux.sh --release-inputs output (linux/<AppImage>,
      <AppImage>.sha256, build-info.linux.json, bundle-facts.linux.txt) is
      the same build as build-info.json, and the AppImage the bytes that
      build hashed; prints "<name> <sha256>". The AppImage is not
      signed and never goes to the signing workflow.
  check-signed <unsigned PE> <signed PE>
      The signed file is the unsigned file plus an Authenticode signature
      (nothing else changed), as the validator's release checks its own.
  signed-facts <build-info.json> <signed dir> <out>
      build-info.json with windows.files' SHA-256 and size of the signed files
      (vendor files unchanged): what each installer must hold.
  tree-hash <dir>
      SHA-256 over "<sha256>  <path>" lines of every file, sorted by path.
"""

import hashlib
import json
import os
import re
import struct
import subprocess
import sys
import time

FORMAT = 1
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PATH_RE = re.compile(r"^[A-Za-z0-9@_+-][A-Za-z0-9@._+-]*(/[A-Za-z0-9@_+-][A-Za-z0-9@._+-]*)*\.(exe|dll|node)$")
DMG_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*\.dmg$")
VERSION_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?$")
# Tauri's bundler writes the bundle type into the main executable (here
# "NSS", NSIS) before it is signed; tauri bundle --no-binary-patching then
# leaves the signed file as it is.
NSIS_MARK = b"__TAURI_BUNDLE_TYPE_VAR_NSS"
UNPATCHED_MARK = b"__TAURI_BUNDLE_TYPE_VAR_UNK"
IDENTIFIERS = {"production": "io.6529.desktop", "dev": "io.6529.desktop.dev"}


def die(msg):
    sys.stderr.write(f"build_info: {msg}\n")
    sys.exit(1)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def pin(path, key):
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line.startswith(key + "="):
                return line.split("=", 1)[1]
    return None


def git(*args):
    try:
        return subprocess.run(["git", "-C", REPO, *args], check=True, capture_output=True, text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        die("could not verify the Desktop checkout")


def tree_hash(root):
    lines = []
    n = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in filenames:
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            # Written by the server at run time; never packaged.
            if "/route-cache/" in f"/{rel}":
                continue
            lines.append(f"{sha256_file(full)}  {rel}\n")
            n += 1
    lines.sort(key=lambda s: s[66:])
    return hashlib.sha256("".join(lines).encode()).hexdigest(), n


def pe_machine(path):
    """The PE machine field (0x8664 x86-64, 0x14c x86), or None."""
    with open(path, "rb") as fh:
        head = fh.read(4096)
    if len(head) < 0x40 or head[:2] != b"MZ":
        return None
    pe = struct.unpack_from("<I", head, 0x3C)[0]
    if pe + 6 > len(head) or head[pe:pe + 4] != b"PE\0\0":
        return None
    return struct.unpack_from("<H", head, pe + 4)[0]


def is_pe64(path):
    return pe_machine(path) == 0x8664


# The NSIS uninstaller is a 32-bit (x86) program: NSIS's stubs are x86. It is
# the only x86 file the signing workflow takes, under exactly this name.
UNINSTALLER = "nsis/uninstall.exe"


CHANNELS = ("stable", "test")


def common(version, identity, web, channel=None):
    if not VERSION_RE.match(version):
        die(f"version {version!r} is not like 1.2.3 or 1.2.3-rc.1")
    if identity not in IDENTIFIERS:
        die("identity is dev or production")
    channel = channel or None
    if identity == "production" and channel not in CHANNELS:
        die("a production build needs its update channel (--channel stable or test; DESKTOP_UPDATE_CHANNEL)")
    if channel is not None and channel not in CHANNELS:
        die(f"update channel {channel!r} is not stable or test")
    status = git("status", "--porcelain", "--untracked-files=normal")
    if identity == "production" and (status or not web):
        die("production needs a clean Desktop checkout and a website build")
    facts = {
        "format": FORMAT,
        "product": "6529 Desktop",
        "version": version,
        "identity": identity,
        "identifier": IDENTIFIERS[identity],
        "desktop_commit": git("rev-parse", "HEAD"),
        "desktop_dirty": bool(status),
        "engine": {
            "commit": pin(os.path.join(REPO, "engine", "ENGINE.pin"), "commit"),
            "version": pin(os.path.join(REPO, "engine", "ENGINE.pin"), "version"),
        },
        "node": {"version": "v" + (pin(os.path.join(REPO, "packaging", "node.pin"), "version") or "")},
        # The release channel compiled in (src-tauri/src/updates.rs); None for
        # dev builds, which have no update check.
        "update_channel": channel,
        "built_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    if web:
        with open(os.path.join(web, "BUILD.json"), encoding="utf-8") as fh:
            source = json.load(fh)
        if identity == "production":
            with open(os.path.join(REPO, "web", "SOURCE.json"), encoding="utf-8") as fh:
                expected = json.load(fh)["website_commit"]
            if not valid_source(source) or source["website_commit"] != expected:
                die("the website build does not match the pinned commit")
        digest, count = tree_hash(web)
        facts["web_bundle"] = {"source": source, "tree_sha256": digest, "files": count}
    return facts


def opt(args, flag, default=None):
    if flag in args:
        i = args.index(flag)
        if i + 1 >= len(args):
            die(f"{flag} needs a value")
        value = args[i + 1]
        del args[i:i + 2]
        return value
    return default


def write(path, obj):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(obj, fh, indent=2, sort_keys=False)
        fh.write("\n")
    os.replace(tmp, path)


def cmd_windows(args):
    version, identity, web = opt(args, "--version"), opt(args, "--identity"), opt(args, "--web")
    channel = opt(args, "--channel")
    if len(args) != 1 or not version or not identity or not web:
        die("usage: windows <signing dir> --version V --identity dev|production --web <web dir>")
    root = os.path.join(args[0], "windows")
    files = []
    apps = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(filenames):
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            if not PATH_RE.match(rel) or ".." in rel:
                die(f"windows/{rel}: not a name the signing workflow takes")
            if rel == UNINSTALLER:
                if pe_machine(full) != 0x14C:
                    die(f"windows/{rel}: not the x86 NSIS uninstaller")
            elif not is_pe64(full):
                die(f"windows/{rel}: not an x86-64 Windows program file")
            role = "vendor" if rel == "node/node.exe" else "sign"
            files.append({"path": rel, "sha256": sha256_file(full), "size": os.path.getsize(full), "role": role})
            if "/" not in rel and rel.endswith(".exe"):
                apps.append(full)
    paths = {f["path"] for f in files}
    for need in ("engine/c6529.exe", "engine/client-signer.exe", "node/node.exe", UNINSTALLER):
        if need not in paths:
            die(f"windows/{need} is missing")
    if len(apps) != 1:
        die(f"windows/ holds {len(apps)} programs at its top, not one (the app)")
    with open(apps[0], "rb") as fh:
        data = fh.read()
    if NSIS_MARK not in data:
        what = "never patched (build it with tauri build --bundles nsis)" if UNPATCHED_MARK in data else "not marked"
        die(f"{os.path.basename(apps[0])}: Tauri's bundle type is {what}; the NSIS bundle type must be written before signing")
    facts = common(version, identity, web, channel)
    facts["windows"] = {"app": os.path.basename(apps[0]), "uninstaller": UNINSTALLER, "files": files}
    write(os.path.join(args[0], "build-info.windows.json"), facts)
    for f in files:
        print(f"  {f['sha256']}  windows/{f['path']} ({f['role']})")


def cmd_macos(args):
    version, identity, web = opt(args, "--version"), opt(args, "--identity"), opt(args, "--web")
    channel = opt(args, "--channel")
    if len(args) != 1 or not version or not identity:
        die("usage: macos <signing dir> --version V --identity dev|production [--web <web dir>]")
    root = os.path.join(args[0], "macos")
    dmgs = sorted(n for n in os.listdir(root) if n.endswith(".dmg"))
    if len(dmgs) != 1 or not DMG_RE.match(dmgs[0]):
        die(f"{root} must hold exactly one <name>.dmg")
    path = os.path.join(root, dmgs[0])
    facts = common(version, identity, web, channel)
    facts["macos"] = {"dmg": {"name": dmgs[0], "sha256": sha256_file(path), "size": os.path.getsize(path)}}
    write(os.path.join(args[0], "build-info.macos.json"), facts)
    print(f"  {facts['macos']['dmg']['sha256']}  macos/{dmgs[0]}")


def valid_source(source):
    return (isinstance(source, dict)
            and source.get("website_clean") is True
            and source.get("website_uncommitted_merges") == []
            and source.get("website_repository") == "6529-Collections/6529seize-frontend"
            and re.fullmatch("[a-f0-9]{40}", source.get("website_commit") or "")
            and re.fullmatch("[a-f0-9]{64}", source.get("website_tree_sha256") or "")
            and bool(source.get("next_build_id"))
            and bool(source.get("wallet_fixtures")))


def cmd_merge(args):
    allow = "--allow-mismatch" in args
    args = [a for a in args if a != "--allow-mismatch"]
    if len(args) != 3:
        die("usage: merge <windows facts> <macos facts> <out> [--allow-mismatch]")
    with open(args[0], encoding="utf-8") as fh:
        w = json.load(fh)
    with open(args[1], encoding="utf-8") as fh:
        m = json.load(fh)
    problems = []
    for key in ("format", "version", "identity", "identifier", "desktop_commit", "engine", "node", "update_channel"):
        if w.get(key) != m.get(key):
            problems.append(f"{key}: windows {w.get(key)!r}, macos {m.get(key)!r}")
    if w.get("desktop_dirty") is not False or m.get("desktop_dirty") is not False:
        problems.append("a build was made from a checkout with uncommitted changes")
    ws, ms = (w.get("web_bundle") or {}).get("source"), (m.get("web_bundle") or {}).get("source")
    if not valid_source(ws) or not valid_source(ms):
        problems.append("both builds need a complete website record")
    elif ws != ms:
        problems.append("the two web bundles come from different sources")
    for p in problems:
        sys.stderr.write(f"build_info: {'warning' if allow else 'refusing'}: {p}\n")
    if problems and not allow:
        sys.exit(1)
    out = {k: w[k] for k in ("format", "product", "version", "identity", "identifier", "desktop_commit",
                             "desktop_dirty", "engine", "node", "update_channel") if k in w}
    out["web_bundle"] = {"windows": w.get("web_bundle"), "macos": m.get("web_bundle")}
    out["windows"] = w["windows"]
    out["macos"] = m["macos"]
    out["built_at"] = {"windows": w.get("built_at"), "macos": m.get("built_at")}
    if problems:
        out["mismatch"] = problems
    write(args[2], out)


# build-linux.sh's names: what Linux builds look for in a release
# (src-tauri/src/updates/check.rs) is the production one.
APPIMAGE_PREFIX = {"production": "6529-Desktop", "dev": "6529-Desktop-Dev"}


def appimage_problem(path):
    """Why PATH is not an x86-64 type 2 AppImage (a 64-bit little-endian ELF
    program with the AppImage type 2 mark, AI and 2, at byte 8), or None."""
    with open(path, "rb") as fh:
        head = fh.read(20)
    if len(head) < 20 or head[:4] != b"\x7fELF":
        return "not an ELF file"
    if head[4] != 2 or head[5] != 1 or struct.unpack_from("<H", head, 18)[0] != 0x3E:
        return "not a 64-bit x86-64 program"
    if head[8:11] != b"AI\x02":
        return "not a type 2 AppImage"
    return None


def cmd_linux(args):
    allow = "--allow-mismatch" in args
    args = [a for a in args if a != "--allow-mismatch"]
    if len(args) != 2:
        die("usage: linux <build-info.json> <Linux inputs> [--allow-mismatch]")
    with open(args[0], encoding="utf-8") as fh:
        facts = json.load(fh)
    root = args[1]
    for need in ("build-info.linux.json", "bundle-facts.linux.txt"):
        if not os.path.isfile(os.path.join(root, need)):
            die(f"{root} has no {need} (packaging/build-linux.sh --release-inputs)")
    if facts.get("identity") not in APPIMAGE_PREFIX:
        die(f"build-info.json has identity {facts.get('identity')!r}")
    want = f"{APPIMAGE_PREFIX[facts['identity']]}_{facts.get('version')}_linux-x86_64.AppImage"
    folder = os.path.join(root, "linux")
    names = sorted(os.listdir(folder)) if os.path.isdir(folder) else []
    if names != [want]:
        die(f"{folder} must hold {want} and nothing else, not {names}")
    path = os.path.join(folder, want)
    if os.path.islink(path) or not os.path.isfile(path):
        die(f"linux/{want} is not a plain file")
    why = appimage_problem(path)
    if why:
        die(f"linux/{want}: {why}")
    # The SHA-256 the Linux build wrote beside the AppImage: the bytes it
    # made, whatever happened to the copy since. Always refused on a
    # mismatch, a dry run included.
    sums = os.path.join(root, want + ".sha256")
    if not os.path.isfile(sums):
        die(f"{root} has no {want}.sha256 (packaging/build-linux.sh --release-inputs)")
    with open(sums, encoding="utf-8") as fh:
        lines = [line.split() for line in fh.read().splitlines() if line.strip()]
    if len(lines) != 1 or len(lines[0]) != 2 or not re.fullmatch(r"[0-9a-f]{64}", lines[0][0]) \
            or lines[0][1].lstrip("*") != want:
        die(f"{want}.sha256 must hold one line, \"<sha256>  {want}\"")
    built = lines[0][0]
    have = sha256_file(path)
    if have != built:
        die(f"linux/{want} has SHA-256 {have}, not {built}, the one its build wrote: a changed or damaged copy")
    with open(os.path.join(root, "build-info.linux.json"), encoding="utf-8") as fh:
        lin = json.load(fh)
    problems = []
    for what, have, need in (
        ("identity", lin.get("identity"), facts.get("identity")),
        ("desktop_commit", lin.get("desktop_commit"), facts.get("desktop_commit")),
        ("engine commit", lin.get("engine_commit"), (facts.get("engine") or {}).get("commit")),
        ("node version", lin.get("node_version"), (facts.get("node") or {}).get("version")),
        ("update_channel", lin.get("update_channel"), facts.get("update_channel")),
    ):
        if have != need:
            problems.append(f"{what}: linux {have!r}, release {need!r}")
    if lin.get("desktop_dirty") is not False:
        problems.append("the Linux build was made from a checkout with uncommitted changes")
    # The release's web sources: merged ({"windows": ..., "macos": ...}) or
    # one platform's ({"source": ...}). Compare the full record from the shared zip.
    web = facts.get("web_bundle") or {}
    parts = [web.get("windows"), web.get("macos")] if ("windows" in web or "macos" in web) else [web]
    sources = [p["source"] for p in parts if isinstance(p, dict) and isinstance(p.get("source"), dict)]
    lin_web = lin.get("web_bundle")

    if not valid_source(lin_web):
        problems.append("the Linux build records no web bundle")
    elif len(sources) != len(parts) or not all(map(valid_source, sources)):
        problems.append("the release records no web source to compare the Linux build's with")
    elif any(s != lin_web for s in sources):
        problems.append("the Linux web bundle comes from another source")
    for p in problems:
        sys.stderr.write(f"build_info: {'warning' if allow else 'refusing'}: {p}\n")
    if problems and not allow:
        sys.exit(1)
    print(f"{want} {built}")


def pe_without_signature(data):
    """The file with its certificate table, the table's directory entry and
    the header checksum taken out: what Authenticode signing changes."""
    if data[:2] != b"MZ":
        raise ValueError("not a PE file")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("not a PE file")
    opt_off = pe + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    dd = opt_off + (112 if magic == 0x20B else 96)
    sec_entry = dd + 4 * 8
    cert_off, cert_size = struct.unpack_from("<II", data, sec_entry)
    out = bytearray(data)
    struct.pack_into("<I", out, opt_off + 64, 0)
    struct.pack_into("<II", out, sec_entry, 0, 0)
    if cert_off:
        if cert_off + cert_size != len(data):
            raise ValueError("the certificate table is not at the end of the file")
        del out[cert_off:]
    # signtool pads the file to 8 bytes before the table.
    return bytes(out).rstrip(b"\0") if cert_off else bytes(out)


def cmd_check_signed(args):
    if len(args) != 2:
        die("usage: check-signed <unsigned PE> <signed PE>")
    with open(args[0], "rb") as fh:
        a = fh.read()
    with open(args[1], "rb") as fh:
        b = fh.read()
    pe = struct.unpack_from("<I", b, 0x3C)[0]
    magic = struct.unpack_from("<H", b, pe + 24)[0]
    dd = pe + 24 + (112 if magic == 0x20B else 96)
    if struct.unpack_from("<II", b, dd + 32) == (0, 0):
        die(f"{args[1]}: no Authenticode signature")
    if pe_without_signature(a).rstrip(b"\0") != pe_without_signature(b):
        die(f"{args[1]} is not {args[0]} plus a signature")
    print(f"  {os.path.basename(args[1])}: the build plus a signature")


def cmd_signed_facts(args):
    if len(args) != 3:
        die("usage: signed-facts <build-info.json> <signed dir> <out>")
    with open(args[0], encoding="utf-8") as fh:
        facts = json.load(fh)
    files = []
    for f in facts["windows"]["files"]:
        g = dict(f)
        if f["role"] == "sign":
            path = os.path.join(args[1], "windows", *f["path"].split("/"))
            g["unsigned_sha256"] = f["sha256"]
            g["sha256"] = sha256_file(path)
            g["size"] = os.path.getsize(path)
        files.append(g)
    facts["windows"]["files"] = files
    facts.pop("macos", None)
    write(args[2], facts)


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        return
    cmd, args = argv[0], list(argv[1:])
    if cmd == "tree-hash":
        if len(args) != 1:
            die("usage: tree-hash <dir>")
        digest, count = tree_hash(args[0])
        print(f"{digest}  {count} files")
        return
    handlers = {"windows": cmd_windows, "macos": cmd_macos, "merge": cmd_merge, "linux": cmd_linux,
                "check-signed": cmd_check_signed, "signed-facts": cmd_signed_facts}
    if cmd not in handlers:
        die(f"unknown command {cmd!r}")
    handlers[cmd](args)


if __name__ == "__main__":
    main(sys.argv[1:])
