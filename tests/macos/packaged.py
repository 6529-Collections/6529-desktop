"""Exercise manual DMG replacement with the Tauri host and the sample site."""
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile
import time

NAME = "6529 Desktop Qualification"
IDENTIFIER = "io.6529.desktop.qualification"
PREFIX = "0.0.900-rehearsal."
RC10 = "f1e047764c9f5037f4c4f90a51c5043f51672cb5"

# Only the sample site runs this probe. Its own Node server records what
# the browser read from the native bridge and the PID of the bundled Node.
PROBE = """
const step = name => fetch('/qualification-' + name, {method: 'POST'});
(async () => {
  await step("page");
  const info = await window.api.getInfo();
  await step("info");
  if (info.app_version !== '0.0.900-rehearsal.1') {
    const deadline = Date.now() + 30000;
    while (true) {
      const client = await window.api.getEngineStatus();
      if (client.running && client.version === REVIEWED_CLIENT) break;
      if (Date.now() >= deadline) throw new Error('The reviewed Client did not start');
      await new Promise(resolve => setTimeout(resolve, 250));
    }
  }
  window.api.onNavigate(() => {});
  window.api.onWalletConnection(() => {});
  await window.api.navigationReady();
  const before = await window.updater.getState();
  await step("settings");
  const saved = await window.store.get('bridge-selftest');
  if (info.app_version === '0.0.900-rehearsal.1') {
    await window.store.set('bridge-selftest', 'synthetic');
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
    if (['/', '/favicon.svg', '/qualification-page', '/qualification-info', '/qualification-settings'].includes(req.url)) {
      fs.appendFileSync(REPORT_FILE + '.steps', req.url + ' ');
      if (req.method === 'POST') return res.writeHead(204).end();
    }
    if (req.method === 'POST' && req.url === '/qualification') {
      let body = '';
      req.on('data', chunk => { body += chunk; });
      req.on('end', () => {
        const output = REPORT_FILE;
        fs.writeFileSync(output + '.tmp', JSON.stringify([process.pid, JSON.parse(body), process.execPath, process.ppid]));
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
    review = json.loads(Path("engine/CLIENT-REVIEW.json").read_bytes())
    version = review["version"] + "+g" + review["commit"][:12]
    probe = PROBE.replace("REVIEWED_CLIENT", json.dumps(version))
    program = source.replace(handle, handle + handler).replace("</script>", probe + "</script>")
    site = root / "server.js"
    site.write_text(program)
    return site


def previous_release(root):
    tag = run("git", "rev-parse", "v0.1.0-rc.10^{commit}", text=True, capture_output=True).stdout.strip()
    if tag != RC10:
        sys.exit("The recorded Desktop RC10 commit does not match its tag.")
    repo = root / "rc10"
    repo.mkdir()
    archive = root / "rc10.tar"
    run("git", "archive", "--format=tar", "-o", archive, RC10)
    run("tar", "-xf", archive, "-C", repo)
    run("npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", cwd=repo)
    print(f"Building the first test app from Desktop RC10 at {RC10}.", flush=True)
    return repo


def package(root, runtime, site, number):
    repo = previous_release(root) if number == 1 else Path.cwd()
    target = Path("src-tauri/target").resolve()
    resources = {runtime: "node/bin/node", str(site): "web/server.js"}
    pair = root / "pair"
    if number != 1:
        for name in ("c6529", "client-signer"):
            resources[str(pair / name)] = "engine/" + name
    config = root / "tauri.qualification.json"
    config.write_text(json.dumps({
        "productName": NAME, "identifier": IDENTIFIER, "version": PREFIX + str(number),
        "bundle": {"active": True, "resources": resources},
    }))
    env = {**os.environ, "CARGO_TARGET_DIR": str(target),
           "DESKTOP_UPDATE_CHANNEL": "test", "DESKTOP_BACKEND_TARGET": "test",
           "DESKTOP_UPDATE_FEED_URL": "http://127.0.0.1:1/releases.json"}
    run("node", "node_modules/@tauri-apps/cli/tauri.js", "build", "--debug", "--ci",
        "--bundles", "app", "--features", "rehearsal", "--config", config, cwd=repo, env=env, timeout=1800)
    folder = target / "debug/bundle/macos"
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
    if number != 1:
        installed = copy / "Contents/Resources/engine"
        for name in ("c6529", "client-signer"):
            if (installed / name).read_bytes() != (pair / name).read_bytes():
                sys.exit(f"The disk image changed {name}.")
        run(sys.executable, "-IB", "packaging/test_client_pair.py", installed)
    return copy


def diagnostics(trace, result):
    # Copy only known milestones. Keep the host's raw messages private.
    raw = trace.read_text(errors="replace")
    log = Path.home() / "Library/Logs" / IDENTIFIER / "web-server.log"
    if log.is_file():
        raw += log.read_text(errors="replace")
    stages = re.findall(r"startup: [a-z ]+\+\d+ ms", raw)
    codes = ("web server failed", "cannot bind local port", "no resource directory for the web bundle",
             "the web bundle is missing", "the web bundle has no", "must be a file inside",
             "web bundle directory", "starting ", "READY4 refused", "READY refused", "fake web:",
             "EADDRINUSE", "MODULE_NOT_FOUND", "SyntaxError", "the web server has stopped",
             "web server stopped", "the main window did not open", "the web server exited",
             "the web server did not answer", "bundled Node runtime is missing", "in-memory credential store",
             "could not start", "native auth: API endpoint", "native auth: no API endpoint", "panicked",
             "main page could not open", "fake web listening", "Permission denied", "engine:")
    print("Host milestones", stages, [code for code in codes if code in raw], flush=True)
    steps = result.with_suffix(".json.steps")
    print("Sample site requests", steps.read_text() if steps.exists() else "none", flush=True)


def launch(live, number, before, after):
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", live)
    info = plistlib.loads((live / "Contents/Info.plist").read_bytes())
    if info["CFBundleIdentifier"] != IDENTIFIER:
        sys.exit("Unexpected app identity.")
    exe = live / "Contents/MacOS" / info["CFBundleExecutable"]
    version = PREFIX + str(number)
    result = live.parent.parent / "result.json"
    result.unlink(missing_ok=True)
    result.with_suffix(".json.steps").unlink(missing_ok=True)
    trace = result.with_suffix(".host")
    env = {key: value for key, value in os.environ.items() if not key.startswith("DESKTOP_")}
    env["DESKTOP_AUTH_STORE"] = "memory"
    if number == 3:
        env["DESKTOP_REHEARSAL_FAIL_START"] = version
    start = time.monotonic()
    with trace.open("wb") as log, subprocess.Popen(
        [exe], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log
    ) as process:
        try:
            if number == 3:
                if process.wait(timeout=45) != 3 or result.exists():
                    sys.exit("The failed-start rehearsal did not exit before page readiness.")
                print("The third build exited with the expected startup failure.", flush=True)
                return
            while not result.exists():
                if process.poll() is not None or time.monotonic() - start > 90:
                    diagnostics(trace, result)
                    sys.exit(f"No response from WKWebView in {version}. Exit code {process.poll()}.")
                time.sleep(0.1)
            pid, state, binary, parent = json.loads(result.read_text())
            if parent != process.pid or not Path(binary).samefile(live / "Contents/Resources/node/bin/node"):
                sys.exit("Desktop did not start its bundled Node executable.")
            arch = "arm64" if os.uname().machine == "arm64" else "x64"
            expected = [version, "tauri", "local", "darwin", arch, "localcore6529", True,
                        version, None if number == 1 else "synthetic", before, before, after, after]
            if state != expected:
                diagnostics(trace, result)
                sys.exit(f"Unexpected native state for {version}: {state}")
            while "startup: main page ready +" not in trace.read_text(errors="replace"):
                if process.poll() is not None or time.monotonic() - start > 90:
                    diagnostics(trace, result)
                    sys.exit(f"The updater never observed a healthy page in {version}.")
                time.sleep(0.1)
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
        # Tauri rejects resource discovery through a symlink. Temporary
        # folders on macOS can start with /var, a link to /private/var.
        root = Path(tmp).resolve(strict=True)
        if root != Path(tmp):
            print("Resolved the temporary folder before launching the app.", flush=True)
        site = sample_site(root)
        run("bash", "engine/build-reviewed.sh", root / "pair", "--candidate", timeout=1200)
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
        print("Manual recovery passed with the sample site and reviewed Client. The apps were not notarized.")


if __name__ == "__main__":
    main(sys.argv[1])
