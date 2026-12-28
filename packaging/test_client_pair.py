"""Exercise the two bundled Client programs with a temporary, empty profile."""
import argparse
from contextlib import contextmanager
import hashlib
import hmac
import http.client
import io
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import threading


def require(ok, message):
    if not ok:
        raise ValueError(message)


def serve(binary, profile, commit, version, env):
    env = dict(env, DESKTOP_STDIN_LIFELINE="1")
    with process([binary, "--data-dir", profile, "serve"], env) as proc:
        hello = json.loads(proc.stdout.readline(4096))
        require(hello["v"] == 1 and hello["host"] == "127.0.0.1" and type(hello["port"]) is int
                and 0 < hello["port"] <= 65535 and re.fullmatch("[0-9a-f]{64}", hello["token"]),
                "unexpected Client ready message")

        def read(route):
            conn = http.client.HTTPConnection("127.0.0.1", hello["port"], timeout=5)
            try:
                conn.request("GET", "/v1/" + route, headers={"Authorization": "Bearer " + hello["token"]})
                response = conn.getresponse()
                require(response.status == 200, f"Client {route} failed")
                return json.loads(response.read(4096))
            finally:
                conn.close()

        require(read("health") == {"v": 1, "ok": True}, "unhealthy Client")
        info = read("version")
        require(info["v"] == info["api"] == 1 and info["commit"] == commit and info["engine"] == version,
                "the running Client differs from the review")
        status = read("status")
        require(status["v"] == 1 and status["profile_store"] is False and type(status["uptime_s"]) is int,
                "unexpected Client status")
        proc.stdin.close()
        require(proc.wait(timeout=10) == 0, "the Client failed to exit when Desktop closed its input")


@contextmanager
def process(command, env):
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          env=env) as proc:
        timer = threading.Timer(45, proc.kill)
        timer.start()
        try:
            yield proc
        finally:
            timer.cancel()
            timer.join()
            if proc.poll() is None:
                proc.kill()


def signer(binary, state, version, env):
    # The public Client protocol authenticates each response, including the initial version.
    key = secrets.token_bytes(32)

    def mac(direction, seq, body):
        message = b"6529-signer-ipc-v1" + direction + seq.to_bytes(8, "big") + body.encode()
        return "0x" + hmac.new(key, message, hashlib.sha256).hexdigest()

    def frame(data):
        encoded = json.dumps(data).encode()
        return len(encoded).to_bytes(4, "big") + encoded

    hello = frame({"v": 1, "session_key": "0x" + key.hex()})
    body = '{"type":"shutdown"}'
    shutdown = frame({"v": 1, "seq": 1, "body": body, "mac": mac(b"q", 1, body)})
    with process([binary, "--keystore", "memory", "--environment", "staging", "--state-dir", state], env) as proc:
        output, _ = proc.communicate(input=hello + shutdown, timeout=30)
        require(proc.returncode == 0, "signer session failed")
    stream = io.BytesIO(output)
    for seq, expected in enumerate([{"type": "ready", "protocol": 1, "version": version}, {"type": "done"}]):
        length = int.from_bytes(stream.read(4), "big")
        require(0 < length <= 4096, "unexpected signer frame length")
        reply = json.loads(stream.read(length))
        require(reply["v"] == 1 and reply["seq"] == seq
                and hmac.compare_digest(reply["mac"], mac(b"r", seq, reply["body"]))
                and json.loads(reply["body"]) == expected, "unexpected signer response")
    require(not stream.read(), "unexpected output after signer shutdown")


def check_pair(directory, commit, version, profile):
    # The programs need neither the release runner's credentials nor its real profile.
    env = {k: v for k, v in os.environ.items() if k.upper() in
           {"PATH", "WINDIR", "SYSTEMROOT", "SYSTEMDRIVE", "PATHEXT", "COMSPEC", "LANG", "LC_ALL"}}
    env.update({name: str(profile) for name in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
                                              "TMPDIR", "TEMP", "TMP")})
    suffix = ".exe" if os.name == "nt" else ""
    engine = directory / ("c6529" + suffix)
    companion = directory / ("client-signer" + suffix)
    for exe, wanted in [(engine, f"c6529 {version}+g{commit[:12]}"), (companion, f"client-signer {version}")]:
        result = subprocess.run([exe, "--version"], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                check=True, timeout=15, env=env)
        require(result.stdout.strip() == wanted, f"unexpected {exe.name} version")
    serve(engine, profile / "engine", commit, version, env)
    signer(companion, profile / "signer", version, env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    data = json.loads((root / "engine/CLIENT-REVIEW.json").read_bytes())
    with tempfile.TemporaryDirectory(prefix="desktop-client-test-") as tmp:
        for _ in range(2):
            check_pair(args.directory.resolve(), data["commit"], data["version"], Path(tmp))
    print("Client service and native signer passed startup, version, shutdown and restart checks.")


if __name__ == "__main__":
    main()
