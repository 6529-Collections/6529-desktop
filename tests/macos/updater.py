"""Build ad-hoc fixtures and run Desktop's installer tests from a real app bundle."""
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile


def run(*args, **kwargs):
    return subprocess.run(args, check=True, timeout=180, **kwargs)


def test_driver():
    build = subprocess.run(
        ["cargo", "test", "--locked", "--lib", "--features", "auto-install",
         "--no-run", "--message-format=json-render-diagnostics"],
        cwd="src-tauri", check=True, stdout=subprocess.PIPE, text=True, timeout=3300,
    )
    [driver] = [
        record["executable"] for line in build.stdout.splitlines()
        if (record := json.loads(line)).get("reason") == "compiler-artifact"
        and record["target"]["name"] == "desktop_6529" and record["executable"]
    ]
    return driver


def bundle(folder, version, driver=None):
    app = folder / "6529 Desktop.app"
    exe = app / "Contents/MacOS/probe"
    exe.parent.mkdir(parents=True)
    if driver:
        run("/usr/bin/ditto", driver, exe)
    else:
        source = f'''
            #include <stdio.h>
            int main(int argc, char **argv) {{
                puts("{version}");
                return argc == 1 ? {19 if version == '1.0.3' else 0} : 0;
            }}
        '''
        run("/usr/bin/clang", "-x", "c", "-", "-o", exe, input=source.encode())
    with (app / "Contents/Info.plist").open("wb") as f:
        plistlib.dump(dict(CFBundleExecutable="probe", CFBundlePackageType="APPL",
                           CFBundleIdentifier="io.6529.desktop.dev",
                           CFBundleName="Desktop updater test", CFBundleVersion=version,
                           CFBundleShortVersionString=version), f)
    run("/usr/bin/codesign", "--force", "--sign", "-", app)
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
    return exe


def main():
    if sys.platform != "darwin":
        sys.exit("This test needs macOS.")
    driver = test_driver()
    with tempfile.TemporaryDirectory(prefix="Desktop α ") as tmp:
        root = Path(tmp)
        exe = bundle(root, "1.0.0", driver)
        for version in ("1.0.0", "1.0.1", "1.0.2", "1.0.3", "1.0.4", "1.0.7"):
            bundle(root / version, version)
        dmg = root / "test.dmg"
        run("/usr/bin/hdiutil", "create", "-quiet", "-srcfolder", root / "1.0.1",
            "-format", "UDZO", "-volname", "Desktop test", dmg)
        run("/usr/bin/codesign", "--sign", "-", dmg)
        run("/usr/bin/codesign", "--verify", dmg)
        test = "updates::auto::apply::macos_qualification::bundles"
        prior = root / "prior.dmg"
        mount = root / "work/mnt"
        mount.mkdir(parents=True)
        run("/usr/bin/hdiutil", "create", "-quiet", "-srcfolder", root / "1.0.7",
            "-format", "UDZO", "-volname", "Desktop prior", prior)
        run("/usr/bin/hdiutil", "attach", "-nobrowse", "-readonly", "-noautoopen",
            "-mountpoint", mount, prior)
        device = mount.stat().st_dev
        try:
            result = run(exe, "--ignored", "--exact", test, "--nocapture",
                         env={**os.environ, "HOME": tmp}, text=True, stdout=subprocess.PIPE)
            print(result.stdout, flush=True)
            if "test result: ok. 1 passed;" not in result.stdout:
                sys.exit("The native bundle test did not run.")
            if mount.stat().st_dev != device or list(mount.parent.glob("mount-*")):
                sys.exit("Desktop disturbed an older image or left its own mountpoint behind.")
            print("The earlier image stayed mounted throughout both refused installs.")
        finally:
            if mount.exists() and mount.stat().st_dev == device and device != mount.parent.stat().st_dev:
                run("/usr/bin/hdiutil", "detach", mount)


if __name__ == "__main__":
    main()
