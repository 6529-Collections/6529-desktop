"""Exercise manual DMG replacement with the Tauri host and the sample site."""
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import time

NAME = "6529 Desktop Qualification"
IDENTIFIER = "io.6529.desktop.qualification"
PREFIX = "0.0.900-rehearsal."

# Only the sample site runs this probe. Its own Node server records what
# WKWebView read from the native bridge and the PID of the bundled Node.
PROBE = """
(async () => {
  const info = await window.api.getInfo();
  const before = await window.updater.getState();
  const saved = await window.store.get('upgrade-fixture');
  if (info.app_version === '0.0.900-rehearsal.1') {
    await window.store.set('upgrade-fixture', 'synthetic');
    await window.updater.setSettings({check: false, auto: false});
  } else if (info.app_version === '0.0.900-rehearsal.4') {
    await window.updater.setSettings({check: true, auto: true});
  }
  const after = await window.updater.getState();
  return [info.app_version, info.shell, info.environment, info.os, info.arch,
          info.scheme, info.supportsInAppUpdates, before.running, saved ?? null,
          before.check, before.auto, after.check, after.auto];
})().catch(() => ['bridge call failed']).then(state =>
  fetch('/qualification', {method: 'POST', body: JSON.stringify(state)}));
"""
HANDLER = """
    if (req.method === 'POST' && req.url === '/qualification') {
      let body = '';
      req.on('data', chunk => { body += chunk; });
      req.on('end', () => {
        const output = REPORT_FILE;
        fs.writeFileSync(output + '.tmp', JSON.stringify([process.pid, JSON.parse(body)]));
        fs.renameSync(output + '.tmp', output);
        res.writeHead(204).end();
      });
      return;
    }
"""


def run(*args, **kwargs):
    return subprocess.run(args, check=True, timeout=kwargs.pop("timeout", 180), **kwargs)


def sample_site(root):
    source = Path("dev/fake-web/server.js").read_text()
    handle = "const handle = (req, res) => {"
    if source.count(handle) != 1 or source.count("</script>") != 1:
        sys.exit("The sample site's probe locations changed.")
    handler = HANDLER.replace("REPORT_FILE", json.dumps(str(root / "result.json")))
    program = source.replace(handle, handle + handler).replace("</script>", PROBE + "</script>")
    site = root / "server.js"
    site.write_text(program)
    return site


def package(root, runtime, site, number):
    config = root / "tauri.qualification.json"
    config.write_text(json.dumps({
        "productName": NAME, "identifier": IDENTIFIER, "version": PREFIX + str(number),
        "bundle": {"active": True, "resources": {runtime: "node/bin/node", str(site): "web/server.js"}},
    }))
    env = {**os.environ, "DESKTOP_UPDATE_CHANNEL": "test", "DESKTOP_BACKEND_TARGET": "test",
           "DESKTOP_UPDATE_FEED_URL": "http://127.0.0.1:1/releases.json"}
    run("node", "node_modules/@tauri-apps/cli/tauri.js", "build", "--debug", "--ci",
        "--bundles", "app", "--features", "rehearsal", "--config", config, env=env, timeout=1800)
    folder = Path("src-tauri/target/debug/bundle/macos")
    app = folder / (NAME + ".app")
    run("/usr/bin/codesign", "--force", "--sign", "-", app)
    dmg = root / f"{number}.dmg"
    run("/usr/bin/hdiutil", "create", "-quiet", "-srcfolder", folder, "-format", "UDZO",
        "-volname", NAME, dmg)
    mount = root / f"mount-{number}"
    mount.mkdir()
    run("/usr/bin/hdiutil", "attach", "-nobrowse", "-noautoopen", "-readonly", "-mountpoint", mount, dmg)
    copy = root / f"version-{number}.app"
    try:
        run("/usr/bin/ditto", mount / app.name, copy)
    finally:
        run("/usr/bin/hdiutil", "detach", "-force", mount)
    node = copy / "Contents/Resources/node/bin/node"
    run("bash", "-ec", 'source packaging/lib.sh; check_node "$1"', "test", node)
    if site.read_bytes() != (copy / "Contents/Resources/web/server.js").read_bytes():
        sys.exit("Unexpected web bundle.")
    return copy


def launch(live, number, before, after):
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", live)
    info = plistlib.loads((live / "Contents/Info.plist").read_bytes())
    if info["CFBundleIdentifier"] != IDENTIFIER:
        sys.exit("Unexpected app identity.")
    exe = live / "Contents/MacOS" / info["CFBundleExecutable"]
    version = PREFIX + str(number)
    result = live.parent.parent / "result.json"
    result.unlink(missing_ok=True)
    env = {key: value for key, value in os.environ.items() if not key.startswith("DESKTOP_")}
    if number == 3:
        env["DESKTOP_REHEARSAL_FAIL_START"] = version
    start = time.monotonic()
    with subprocess.Popen([exe], env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            if number == 3:
                if process.wait(timeout=45) != 3 or result.exists():
                    sys.exit("The failed-start rehearsal did not exit before page readiness.")
                print("The third build exited with the expected startup failure.", flush=True)
                return
            while not result.exists():
                if process.poll() is not None or time.monotonic() - start > 90:
                    sys.exit(f"No response from WKWebView in {version}.")
                time.sleep(0.1)
            pid, state = json.loads(result.read_text())
            arch = "arm64" if os.uname().machine == "arm64" else "x64"
            expected = [version, "tauri", "local", "darwin", arch, "localcore6529", True,
                        version, None if number == 1 else "synthetic", before, before, after, after]
            if state != expected:
                sys.exit(f"Unexpected native state for {version}: {state}")
            print(f"WKWebView confirmed {version}, profile and update settings in "
                  f"{time.monotonic() - start:.2f} s.", flush=True)
            process.terminate()
            if process.wait(timeout=20) != 0:
                sys.exit("Desktop did not exit normally.")
        finally:
            if process.poll() is None:
                process.kill()
    deadline = time.monotonic() + 15
    while True:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return
        if time.monotonic() > deadline:
            sys.exit("The sample site's Node process survived Desktop.")
        time.sleep(0.2)


def main(runtime):
    if sys.platform != "darwin" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        sys.exit("Use a disposable GitHub-hosted Mac.")
    if (Path.home() / "Library/Application Support" / IDENTIFIER).exists():
        sys.exit("The qualification profile already exists.")
    with tempfile.TemporaryDirectory(prefix="desktop-") as tmp:
        root = Path(tmp)
        site = sample_site(root)
        live = root / "Applications Ω" / (NAME + ".app")
        live.parent.mkdir()
        for number in (1, 2, 3, 4):
            candidate = package(root, runtime, site, number)
            previous = root / f"before-{number}.app"
            if live.exists():
                live.rename(previous)
            candidate.rename(live)
            launch(live, number, number == 1, number == 4)
            if number == 3:
                live.rename(root / "failed.app")
                previous.rename(live)
                launch(live, 2, False, False)
        launch(live, 4, True, True)
        print("Manual recovery passed with the sample site. Core and notarization were excluded.")


if __name__ == "__main__":
    main(sys.argv[1])
