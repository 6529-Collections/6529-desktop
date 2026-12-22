"""Check the installed, hash-verified Node and sample site on loopback before Tauri starts."""

import http.client
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def probe(node, web):
    keep = ("SystemRoot", "windir", "SystemDrive", "TEMP", "TMP", "USERPROFILE", "APPDATA",
            "LOCALAPPDATA", "ProgramData", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE")
    env = {key: os.environ[key] for key in keep if key in os.environ}
    env.update(PORT="0", HOSTNAME="127.0.0.1", DESKTOP_STDIN_LIFELINE="1",
               DESKTOP_RENDERER_DIR=str(web), NODE_ENV="production", NEXT_TELEMETRY_DISABLED="1")
    with tempfile.TemporaryDirectory() as temp:
        log = Path(temp) / "node.log"
        with log.open("wb") as output, subprocess.Popen(
            [node, web / "server.js"], cwd=web, env=env,
            stdin=subprocess.PIPE, stdout=output, stderr=output,
        ) as process:
            try:
                deadline = time.monotonic() + 30
                while True:
                    text = log.read_text(errors="replace")
                    ready = re.search(r"(?:fake web listening on http://127\.0\.0\.1|READY4 http://localhost):(\d+)", text)
                    if ready:
                        break
                    if process.poll() is not None or time.monotonic() >= deadline:
                        codes = re.findall(r"ERR_[A-Z_]+|MODULE_NOT_FOUND|EADDRINUSE|EACCES|SyntaxError|TypeError", text)
                        sys.exit(f"Node failed before readiness. Exit {process.poll()}, diagnostics {codes[:6]}")
                    time.sleep(0.1)
                conn = http.client.HTTPConnection("127.0.0.1", int(ready[1]), timeout=10)
                try:
                    conn.request("GET", "/favicon.svg")
                    if conn.getresponse().status != 200:
                        sys.exit("Installed server failed the startup probe")
                finally:
                    conn.close()
                process.stdin.close()
                if process.wait(timeout=15) != 0:
                    sys.exit("Installed server failed to exit cleanly")
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)
    print("Installed Node answered the startup probe and exited on pipe closure.")


if __name__ == "__main__":
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or sys.platform != "win32":
        sys.exit("Requires a disposable Windows runner")
    path = Path(sys.argv[1]).resolve(strict=True)
    probe(path / "node/node.exe", path / "web")
