"""Build disposable Desktop upgrade fixtures offline with the producer's TEST keys.

Run python -I packaging/test-release-transition.py NEW_DIRECTORY. The installers
are plain text. No real feed, release, cloud service or signing identity is used.
"""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys


def producer(*args, refusal=None):
    tool = Path(__file__).parent / "signing" / "releases_feed.py"
    result = subprocess.run([sys.executable, "-I", tool, *args], capture_output=True, text=True)
    if refusal is not None:
        if result.returncode == 0 or refusal not in result.stderr:
            raise SystemExit(f"expected refusal containing {refusal!r}, got {result.stderr!r}")
        print("refused:", refusal)
    elif result.returncode:
        raise SystemExit(result.stderr)
    return result.stdout.strip()


def add(feed, version, universal=False, channel="stable", mode=None):
    folder = feed.parent / version
    folder.mkdir(exist_ok=True)
    notes = folder / "notes.txt"
    notes.write_text("Offline Desktop upgrade test. No executable files.", encoding="ascii")
    manifest = {"identity": "dev", "version": version, "commit": "3" * 40}
    files = {
        "release.json": json.dumps(manifest).encode(),
        f"6529-Desktop_{version}_windows-x64-setup.exe": b"TEST ONLY windows",
        f"6529-Desktop_{version}_macos-arm64.dmg": b"TEST ONLY mac",
    }
    if universal:
        files[f"6529-Desktop_{version}_linux-x86_64.AppImage"] = b"TEST ONLY linux"
        files[f"6529-Desktop_{version}_macos-universal.dmg"] = b"TEST ONLY mac"
    sums = []
    for name, data in files.items():
        (folder / name).write_bytes(data)
        sums.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
    (folder / "SHA256SUMS").write_bytes("".join(sums).encode())
    options = [mode] if mode else []
    producer("add", feed, folder, version, "--notes-file", notes, "--channel", channel, "--test-key", *options)


def finish(feed, *, dual):
    if dual:
        producer("cosign-test", feed, "--test-key")
    producer("digest", feed)
    producer("attach", feed, producer("sign-test", feed), "--test-key")
    producer("bundle", feed, "--test-key")
    required = ["--require-pq"] if dual else []
    print(feed.name, producer("check-bundle", feed / "releases.bundle.json",
                              "--match-pair", feed, "--test-key", *required))
    return json.loads((feed / "releases.json").read_bytes())


def main(folder):
    producer("openssl")
    folder.mkdir()
    legacy, both, upgrade = (folder / n for n in ("legacy", "cosigned", "upgrade"))
    legacy.mkdir()
    add(legacy, "0.1.0-rc.4")
    first = finish(legacy, dual=False)
    shutil.copytree(legacy, both)
    producer("resign", both, "--test-key")
    bridge = finish(both, dual=True)
    shutil.copytree(both, upgrade)
    add(upgrade, "0.1.0-rc.6", universal=True)
    last = finish(upgrade, dual=True)
    if not first["sequence"] < bridge["sequence"] < last["sequence"]:
        raise SystemExit("list sequence failed to increase")
    if first["releases"] != bridge["releases"] or bridge["releases"] != last["releases"][1:]:
        raise SystemExit("upgrade changed the previous release")
    if "pq_signatures" in first or last["releases"][0]["version"] != "0.1.0-rc.6":
        raise SystemExit("unexpected legacy or candidate list")
    files = folder / "0.1.0-rc.6"
    producer("add", upgrade, files, files.name, "--notes-file", files / "notes.txt",
             "--channel", "stable", "--test-key", "--defer-macos", refusal="going back to it needs it")
    producer("add", both, files, files.name, "--notes-file", files / "notes.txt", "--test-key",
             "--manual-macos", "--defer-macos", refusal="choose only one")
    for stage, channel, mode, count in [
        ("test-channel", "test", None, 2),
        ("deferred", "stable", "--defer-macos", 0),
        ("manual", "stable", "--manual-macos", 1),
    ]:
        path = folder / stage
        shutil.copytree(both, path)
        add(path, "0.1.0-rc.6", universal=True, channel=channel, mode=mode)
        candidate = finish(path, dual=True)
        latest = candidate["releases"][0]
        images = [f for f in latest["files"] if f["name"].endswith(".dmg")]
        if len(images) != count or latest["channel"] != channel:
            raise SystemExit("unexpected channels or macOS images")
        if stage == "manual":
            if images[0]["name"] != f"6529-Desktop_{files.name}_macos-universal.dmg":
                raise SystemExit("manual Mac delivery listed the legacy installer")
            expected = [f for f in last["releases"][0]["files"] if not f["name"].endswith("_macos-arm64.dmg")]
            if latest["files"] != expected:
                raise SystemExit("manual Mac delivery changed another file")
        if candidate["releases"][1:] != bridge["releases"]:
            raise SystemExit("macOS deferral changed the previous release")
    for old, new, reason in [
        (legacy, both, None),
        (both, upgrade, None),
        (both, folder / "manual", None),
        (legacy, upgrade, "re-sign it unchanged first"),
        (both, both, "not newer"),
        (upgrade, both, "not newer"),
        (both, legacy, "no post-quantum co-signature"),
    ]:
        outcome = producer("check-transition", new / "releases.bundle.json", old, "--test-key", refusal=reason)
        if outcome:
            print(outcome)
    producer("check-bundle", both / "releases.bundle.json", "--match-pair", upgrade, "--test-key",
             refusal="releases.json does not match")
    mismatch = folder / "mismatch"
    mismatch.mkdir()
    shutil.copy(both / "releases.json", mismatch)
    shutil.copy(upgrade / "releases.json.sig", mismatch)
    producer("check-bundle", both / "releases.bundle.json", "--match-pair", mismatch, "--test-key",
             refusal="releases.json.sig does not match")
    producer("check-transition", upgrade / "releases.bundle.json", mismatch, "--test-key",
             refusal="does not verify")
    # Publication compares the signed candidate with the served list, even
    # when the publisher prepared it from a different local copy.
    changed = folder / "changed-appimage"
    shutil.copytree(upgrade, changed)
    producer("resign", changed, "--test-key")
    path = changed / "releases.json.next"
    candidate = json.loads(path.read_bytes())
    image = next(f for f in candidate["releases"][0]["files"] if f["name"].endswith(".AppImage"))
    image["size"] += 1
    path.write_bytes((json.dumps(candidate, separators=(",", ":")) + "\n").encode())
    finish(changed, dual=True)
    producer("check-transition", changed / "releases.bundle.json", upgrade, "--test-key",
             refusal="Keep the original AppImage record")
    producer("ledger-add", folder, upgrade)
    producer("ledger-check", folder, upgrade)
    producer("ledger-check", folder, both, refusal="older than published")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("expected a new output directory")
    main(Path(sys.argv[1]))
