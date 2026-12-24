"""Verify the assembled universal macOS release on a Mac without starting the app."""

import hashlib
import json
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def images(folder, expected):
    raw = (folder / "release.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != expected:
        raise ValueError("release.json differs from the assembly record")
    record = json.loads(raw)
    if ("dry_run" in record or record["identity"] != "production"
            or record["identifier"] != "io.6529.desktop"):
        raise ValueError("expected a production release")
    version = record["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version):
        raise ValueError("invalid Desktop version")
    names = [f"6529-Desktop_{version}_macos-{arch}.dmg" for arch in ("universal", "arm64")]
    dmg = record["macos"]["dmg"]
    if [dmg["name"], dmg["also_listed_as"]] != names:
        raise ValueError("expected the universal image and its Apple silicon copy")
    # macos.dmg.sha256 describes the unsigned input. The final hashes are here.
    files = [item for item in record["release"]["files"] if item["name"].endswith(".dmg")]
    if sorted(item["name"] for item in files) != sorted(names):
        raise ValueError("unexpected release disk image list")
    sha = files[0]["sha256"]
    for item in files:
        name = item["name"]
        path = folder / name
        if (item["sha256"] != sha or record["components_by_installer"][name]["sha256"] != sha
                or path.is_symlink() or not path.is_file() or path.stat().st_size != item["size"]
                or digest(path) != sha):
            raise ValueError(f"{name} differs from the assembled release")
    return folder / names[0], sha


def check(*args):
    subprocess.run(args, check=True)


def check_app(mount):
    app = mount / "6529 Desktop.app"
    if app.is_symlink() or list(mount.glob("*.app")) != [app] or not app.is_dir():
        raise ValueError("expected one 6529 Desktop app")
    check("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    check("/usr/sbin/spctl", "-a", "-vv", "-t", "exec", app)
    contents = app / "Contents"
    with (contents / "Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    if info["CFBundleIdentifier"] != "io.6529.desktop":
        raise ValueError("unexpected app identity")
    exe = info["CFBundleExecutable"]
    if not exe or Path(exe).name != exe or exe == "..":
        raise ValueError("invalid app executable name")
    resources = contents / "Resources"
    for program in (contents / "MacOS" / exe, resources / "node/bin/node",
                    resources / "engine/c6529", resources / "engine/client-signer"):
        check("/usr/bin/lipo", program, "-verify_arch", "arm64", "x86_64")


def verify(folder, expected):
    dmg, sha = images(folder, expected)
    check("/usr/sbin/spctl", "-a", "-vv", "-t", "open", "--context", "context:primary-signature", dmg)
    check("/usr/bin/xcrun", "stapler", "validate", dmg)
    mount = Path(tempfile.mkdtemp(prefix="desktop-verify-"))
    try:
        check("/usr/bin/hdiutil", "attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint", mount, dmg)
        try:
            check_app(mount)
        finally:
            check("/usr/bin/hdiutil", "detach", "-quiet", mount)
    finally:
        # Never recursively remove the contents of a mount that failed to detach.
        if not mount.is_mount():
            mount.rmdir()
    images(folder, expected)
    return sha


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.platform != "darwin":
        sys.exit("On a Mac run verify_release.py RELEASE_DIR RELEASE_JSON_SHA256")
    try:
        verified = verify(Path(sys.argv[1]).resolve(), sys.argv[2])
    except (OSError, ValueError, KeyError, TypeError, plistlib.InvalidFileException,
            subprocess.CalledProcessError) as error:
        sys.exit(f"Mac verification failed: {error}")
    print(f"Verified macOS disk images SHA-256 {verified} for release.json SHA-256 {sys.argv[2]}")
