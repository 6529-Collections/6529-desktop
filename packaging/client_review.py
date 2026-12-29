"""Tie each Desktop release to its review of the public Client source."""
import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
REVIEW = "engine/CLIENT-REVIEW.json"
CLIENT = "6529-Collections/6529-client"
CLIENT_ID = 1515555334
DESKTOP = "6529-Collections/6529-desktop"
SHA = r"[0-9a-f]{40}"
VERSION = r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-rc\.(0|[1-9][0-9]*))?"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def unique(items):
    result = {}
    for key, value in items:
        require(key not in result, f"duplicate field {key}")
        result[key] = value
    return result


def load(data):
    obj = json.loads(data, object_pairs_hook=unique)
    require(isinstance(obj, dict), "expected a JSON object")
    return obj


def pin(text):
    pairs = []
    for line in text.splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, sep, value = line.partition("=")
        require(sep and re.fullmatch("[a-z0-9_]+", name) and value == value.strip(), "invalid pin line")
        pairs.append((name, value))
    return unique(pairs)


def version_key(version):
    match = re.fullmatch(VERSION, version)
    require(match, f"unexpected version {version!r}")
    major, minor, patch, rc = match.groups()
    return int(major), int(minor), int(patch), rc is None, int(rc or 0)


def one(text, pattern, message):
    found = re.findall(pattern, text, re.MULTILINE)
    require(len(found) == 1, message)
    return found[0]


def review(root, candidate=False):
    data = load((root / REVIEW).read_bytes())
    prev = data["previous"]
    require(set(data) == {"desktop_version", "previous", "repository", "repository_id", "reviewed_main",
                          "commit", "tree", "version", "archive_sha256", "decision", "reason"}
            and isinstance(prev, dict) and set(prev) == {"desktop_version", "commit", "version"},
            "unexpected review fields")
    require(data["repository"] == CLIENT and type(data["repository_id"]) is int
            and data["repository_id"] == CLIENT_ID, "wrong Client repository")
    for key in ("reviewed_main", "commit", "tree"):
        require(re.fullmatch(SHA, data[key]), f"expected the full {key} ID")
    require(re.fullmatch(SHA, prev["commit"]), "invalid previous commit")
    require(re.fullmatch("[0-9a-f]{64}", data["archive_sha256"]), "invalid source checksum")
    version_key(data["version"])
    version_key(prev["version"])
    engine = pin((root / "engine/ENGINE.pin").read_text(encoding="utf-8"))
    inputs = pin((root / "packaging/linux/release-inputs.pin").read_text(encoding="utf-8"))
    require(engine == {"commit": data["commit"], "version": data["version"]},
            "review differs from engine/ENGINE.pin")
    require((inputs["engine_commit"], inputs["engine_src_sha256"]) == (data["commit"], data["archive_sha256"]),
            "review differs from packaging/linux/release-inputs.pin")
    decision = "retain" if prev["commit"] == data["commit"] else "update"
    require(data["decision"] == decision, f"expected decision {decision}")
    if decision == "retain":
        require(prev["version"] == data["version"], "same commit with different versions")
    reason = data["reason"]
    require(isinstance(reason, str) and reason.strip() and reason.strip().lower() not in ("todo", "tbd", "n/a"),
            "explain the Client decision")
    app = load((root / "src-tauri/tauri.conf.json").read_bytes())["version"]
    cargo = (root / "src-tauri/Cargo.toml").read_text(encoding="utf-8").split("\n[", 1)[0]
    require(one(cargo, r'^version = "([^"]+)"$', "missing Desktop package version") == app,
            "Desktop versions differ")
    released = version_key(prev["desktop_version"])
    current = version_key(app)
    # A source change can precede the version PR. Only CI can check a pending review.
    if not (candidate and data["desktop_version"] is None and current == released):
        require(data["desktop_version"] == app and current > released,
                f"record a Client review for Desktop {app} after {prev['desktop_version']}")
    return data


def get(host, path):
    for attempt in range(3):
        conn = http.client.HTTPSConnection(host, timeout=30)
        try:
            conn.request("GET", path, headers={"User-Agent": "6529-desktop-client-review"})
            r = conn.getresponse()
            if r.status == 200:
                return r.read(1024 * 1024)
            wait = r.getheader("Retry-After")
            if wait is None and r.status in (500, 502, 503, 504):
                wait = str(2 ** attempt)
            require(attempt < 2 and r.status in (403, 429, 500, 502, 503, 504)
                    and re.fullmatch("[0-9]{1,2}", wait or "") and int(wait) <= 10,
                    f"{host}{path} returned HTTP {r.status}")
        finally:
            conn.close()
        time.sleep(max(1, int(wait)))


def git(root, *args):
    env = {k: v for k, v in os.environ.items() if k.upper() in
           {"PATH", "WINDIR", "SYSTEMROOT", "SYSTEMDRIVE", "PATHEXT", "COMSPEC", "TEMP", "TMP", "TMPDIR"}}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0",
               GIT_ALLOW_PROTOCOL="https", GIT_NO_REPLACE_OBJECTS="1")
    return subprocess.check_output(["git", "-c", "credential.helper=", "-c", "http.followRedirects=false",
                                    "-c", "core.autocrlf=false", "-c", "fetch.fsckObjects=true",
                                    "-c", "core.hooksPath=" + os.devnull, *args],
                                   cwd=root, env=env, stdin=subprocess.DEVNULL, timeout=180)


def verify_source(repo, data):
    commit = data["commit"]
    history = git(repo, "rev-list", "--first-parent", "FETCH_HEAD").decode().splitlines()
    require(data["reviewed_main"] in history and commit in history[history.index(data["reviewed_main"]):],
            "the selected Client commit must be on the reviewed public main")
    require(git(repo, "rev-parse", commit + "^{tree}").decode().strip() == data["tree"], "Client tree changed")

    def manifest(path):
        return git(repo, "show", commit + ":" + path).decode("utf-8")

    package = manifest("Cargo.toml").split("[workspace.package]\n", 1)
    require(len(package) == 2 and one(package[1].split("\n[", 1)[0], r'^version = "([^"]+)"$',
                                    "missing Client version") == data["version"], "Client version differs")
    for folder, name in (("cli", "client-cli"), ("signer", "client-signer")):
        crate = manifest(f"crates/{folder}/Cargo.toml").split("\n[", 1)[0].splitlines()
        require(f'name = "{name}"' in crate and "version.workspace = true" in crate,
                f"{name} must use the reviewed workspace version")
    archive = git(repo, "archive", "--format=tar", commit)
    require(hashlib.sha256(archive).hexdigest() == data["archive_sha256"], "Client archive checksum differs")
    return archive


def previous_tag(data, refs):
    # A new version can already have its own tag by the time the job starts.
    names = [line.split("\t")[1][len("refs/tags/v"):] for line in refs.splitlines()
             if "\trefs/tags/v" in line]
    target = data["desktop_version"]
    tags = [name for name in names if re.fullmatch(VERSION, name)
            and (target is None or version_key(name) < version_key(target))]
    require(tags and max(tags, key=version_key) == data["previous"]["desktop_version"],
            "compare with the preceding Desktop tag")


def check_public(data):
    # Reusing a repository name does not carry its Git history across a rename.
    meta = load(get("api.github.com", "/repos/" + CLIENT))
    require(meta["id"] == CLIENT_ID and meta["full_name"] == CLIENT and meta["private"] is False
            and meta["default_branch"] == "main" and not meta["archived"], "unexpected public Client repository")
    return checked_archive(data)


def checked_archive(data):
    with tempfile.TemporaryDirectory(prefix="desktop-client-") as repo:
        refs = git(repo, "ls-remote", "--refs", "--tags", f"https://github.com/{DESKTOP}.git", "v*")
        previous_tag(data, refs.decode("utf-8"))
        prev = data["previous"]
        last_pin = get("raw.githubusercontent.com", f"/{DESKTOP}/v{prev['desktop_version']}/engine/ENGINE.pin")
        require(pin(last_pin.decode("utf-8")) == {key: prev[key] for key in ("commit", "version")},
                "previous Client differs from the Desktop tag")
        git(repo, "init", "--quiet", "--template=")
        git(repo, "fetch", "--quiet", "--no-tags", "--no-recurse-submodules",
            f"https://github.com/{CLIENT}.git", "refs/heads/main")
        return verify_source(repo, data)


def check_facts(root, data, facts, installers=None):
    require(data["desktop_version"] is not None and facts["version"] == data["desktop_version"],
            "build version differs from this review")
    require(facts["engine"] == {"commit": data["commit"], "version": data["version"]},
            "the built Client differs from the review")
    head = git(root, "rev-parse", "HEAD").decode().strip()
    require(facts["desktop_commit"] == head and facts["desktop_dirty"] is False,
            "use the clean Desktop commit that built this release")
    if installers is not None:
        recorded = facts["release"]["files"]
        components = facts["components_by_installer"]
        names = {f["name"] for f in recorded}
        require(names and len(names) == len(recorded) and set(components) == names
                and sorted(recorded, key=lambda f: f["name"]) == installers
                and all(components[f["name"]]["core"] == facts["engine"]
                        and components[f["name"]]["desktop"] == head
                        and components[f["name"]]["sha256"] == f["sha256"] for f in recorded),
                "installer differs from the reviewed source")
    for path in (REVIEW, "engine/ENGINE.pin", "packaging/linux/release-inputs.pin"):
        require(git(root, "show", head + ":" + path) == (root / path).read_bytes(),
                f"uncommitted change to {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", action="store_true", help="allow an unnumbered source review in CI")
    records = parser.add_mutually_exclusive_group()
    records.add_argument("--facts", type=Path, help="check the signing inputs in build-info.json")
    records.add_argument("--release", action="store_true", help="check the release list's manifest and files on stdin")
    parser.add_argument("--public", action="store_true", help="verify public Client history and source")
    parser.add_argument("--archive", type=Path, help="write the checked public source tar to a new file")
    args = parser.parse_args()
    if args.candidate and (args.facts or args.release):
        parser.error("a candidate cannot certify a release")
    try:
        data = review(ROOT, args.candidate)
        if args.facts:
            check_facts(ROOT, data, load(args.facts.read_bytes()))
        if args.release:
            entry = load(sys.stdin.buffer.read())
            require(isinstance(entry["installers"], list), "expected the checked installers")
            check_facts(ROOT, data, load(entry["manifest"]), entry["installers"])
        if args.public or args.archive:
            # Linux Rust checks the live repository ID once for all PR jobs.
            # Release jobs and explicit --public checks verify it themselves.
            source = checked_archive(data) if args.candidate and not args.public else check_public(data)
            if args.archive:
                with args.archive.open("xb") as out:
                    out.write(source)
        print(f"Desktop {data['desktop_version'] or 'candidate'}: {data['decision']} Client "
              f"{data['version']} at {data['commit']}. {data['reason']}")
    except (KeyError, OSError, TypeError, ValueError, subprocess.SubprocessError, http.client.HTTPException) as e:
        sys.exit(f"{REVIEW}: {e}")


if __name__ == "__main__":
    main()
