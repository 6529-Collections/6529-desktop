"""Run the Linux updater through the real bridge, Node server and WebKitGTK."""
import hashlib
import json
import os
import queue
import select
import stat
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit


def version(n):
    return f"0.0.900-rehearsal.{n}"


def digest(path):
    with path.open("rb") as f:
        hasher = hashlib.sha256()
        for block in iter(lambda: f.read(1024 ** 2), b""):
            hasher.update(block)
        return hasher.hexdigest()


def artifact(n):
    image, = (releases / version(n)).glob("*.AppImage")
    return image


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, data, offset=0):
        self.send_response(206 if offset else 200)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data) - offset))
        if offset:
            self.send_header("Content-Range", f"bytes {offset}-{len(data)-1}/{len(data)}")
        self.end_headers()
        self.wfile.write(data[offset:])

    def do_POST(self):
        if self.path != "/control":
            return self.send_error(404)
        message = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        event, data = message["event"], message.get("payload")
        case = self.server.case
        reply = ""
        if event == "poll":
            case.poll_count += 1
            try:
                reply = case.commands.get_nowait()
            except queue.Empty:
                pass
        else:
            case.events.append((message.get("version"), event, data))
            if event == "info" and case.defer:
                reply = "defer"
        self.respond(reply.encode())

    def do_GET(self):
        case = self.server.case
        n = case.feed
        path = urlsplit(self.path).path
        if path in ("/desktop-releases.json", "/desktop-releases.json.sig"):
            manifest = case.manifest or f"feed{n}"
            if path.endswith(".sig"):
                case.signatures.append(manifest)
            self.respond((releases / manifest / path.removeprefix("/desktop-")).read_bytes())
            return
        if path != f"/download/{version(n)}/{artifact(n).name}":
            return self.send_error(404)

        case.downloads.append(n)
        blob = artifact(n).read_bytes()
        if case.name == "corrupt":
            blob = blob[:-1] + bytes([blob[-1] ^ 1])
        if case.name == "retry":
            if len(case.downloads) == 1:
                self.send_response(200)
                self.send_header("Content-Length", str(len(blob)))
                self.end_headers()
                self.wfile.write(blob[:3 * 1024 ** 2])
                self.close_connection = True
                return
            header = self.headers["Range"]
            assert header.startswith("bytes=") and header.endswith("-")
            offset = int(header[6:-1])
            assert 0 < offset <= 3 * 1024 ** 2
            case.resumed = offset
            return self.respond(blob, offset)
        self.respond(blob)


class Server(ThreadingHTTPServer):
    def handle_error(self, request, address):
        self.case.error = sys.exc_info()[1]


class Case:
    def __init__(self, name, path):
        self.name = name
        self.home = path / "home"
        self.env = os.environ.copy()
        for key, sub in {
            "HOME": "", "TMPDIR": ".tmp", "XDG_RUNTIME_DIR": ".run",
            "XDG_CACHE_HOME": ".cache", "XDG_CONFIG_HOME": ".config",
            "XDG_STATE_HOME": ".local/state", "XDG_DATA_HOME": ".local/share"
        }.items():
            d = self.home / sub
            d.mkdir(parents=True, mode=0o700, exist_ok=True)
            self.env[key] = str(d)
        if wayland:
            # Only the disposable guest session owns the Wayland and bus sockets.
            self.env["XDG_RUNTIME_DIR"] = os.environ["XDG_RUNTIME_DIR"]
        if mode == "extract":
            self.env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
        else:
            self.env["FUSERMOUNT_PROG"] = shutil.which("fusermount3")
        self.env["DESKTOP_REHEARSAL_NORMAL_DELAY"] = (
            "0-0" if name in ("migration", "settings") else "1800-1800"
        )
        if name in ("recovery", "promotion_then_rollback", "interrupted_rollback"):
            self.env["DESKTOP_REHEARSAL_FAIL_START"] = version(2)
        self.app = path / "Applications" / "Renamed \u0394 6529.AppImage"
        # The type-2 FUSE runtime splits the two-byte Greek letter here.
        if name in ("startup", "restart", "launcher"):
            self.app = self.app.with_name("6529 \u03a9 AppImage.AppImage")
        self.app.parent.mkdir()
        first = 0 if name == "migration" else 1
        self.marker = {"origin": version(first), "value": 6529}
        self.data = self.home / ".local/share/io.6529.desktop.dev"
        self.store = self.data / "store.json"
        self.saved_store = None
        shutil.copy2(artifact(first), self.app)
        self.poll_count = 0
        self.commands = queue.Queue()
        self.events = []
        self.downloads = []
        self.feed = 2
        self.manifest = None
        self.signatures = []
        self.resumed = 0
        self.defer = False
        self.error = None
        self.log = path / "output"

    def check(self):
        if self.error:
            raise self.error
        for _, event, value in self.events:
            if event == "error":
                raise AssertionError(value)

    def event(self, n, name, value=None, timeout=None):
        if timeout is None:
            timeout = 80 if wayland else 35
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.check()
            for v, event, payload in self.events:
                if (v, event) == (version(n), name):
                    if value is None or (payload["id"] if name == "state" else payload) == value:
                        return payload
            time.sleep(0.1)
        raise AssertionError((n, name, value, self.events[-8:]))

    def slot(self):
        key = hashlib.sha256(os.fsencode(self.app.name)).hexdigest()
        return self.app.parent / f".6529-update-{key}"

    def previous(self, n):
        path = self.slot() / "previous"
        if n is None:
            assert not path.exists()
        else:
            assert digest(path) == hashes[n] and os.access(path, os.X_OK)

    def installed(self, n):
        assert digest(self.app) == hashes[n] and os.access(self.app, os.X_OK)
        assert not self.app.stat().st_mode & (stat.S_IWGRP | stat.S_IWOTH)
        if self.saved_store:
            assert digest(self.store) == self.saved_store

    def state(self, shared=False):
        root = self.data / "update"
        if not shared:
            root = root / "appimages" / hashlib.sha256(os.fsencode(self.app)).hexdigest()
        return json.loads((root / "auto.json").read_text())

    def start(self, *args, handler=False):
        self.events.clear()
        # Move the one-second rehearsal hold well outside this launch.
        point = (int(time.time()) + 3600) % 86400
        self.env["DESKTOP_REHEARSAL_HOLD"] = f"{point}-{(point + 1) % 86400}"
        command = [self.app, *args]
        if handler:
            entry = self.data.parent / "applications/io.6529.desktop.dev-handler.desktop"
            command = ["gio", "launch", entry, *args]
        with self.log.open("ab") as log:
            return subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log,
                                    stderr=subprocess.STDOUT, env=self.env, cwd=self.home)

    def loaded(self, n):
        info = self.event(n, "info")
        support = n > 0 and self.name != "readonly"
        assert info == {"os": "linux", "arch": "x64", "supports": support, "scheme": "localcore6529"}, info
        handler = self.data.parent / "applications/io.6529.desktop.dev-handler.desktop"
        entry = handler.read_text()
        assert f'Exec="{self.app}" %u' in entry and "x-scheme-handler/localcore6529" in entry
        if self.defer:
            self.event(n, "deferred", True)
        else:
            marker = self.event(n, "ready")
            assert marker == self.marker == json.loads(self.store.read_text())["bridge-selftest"]
            self.saved_store = self.saved_store or digest(self.store)
        row = (self.home / "starts").read_text(errors="surrogateescape").splitlines()[-1]
        pid, outer, inner, argc = row.split("\t")
        assert Path(outer) == self.app
        assert os.path.ismount(inner) == (mode == "fuse")
        self.host = Path(inner) / "usr/bin/desktop-6529"
        self.pid = int(pid)
        assert Path(f"/proc/{pid}/exe").readlink() == self.host
        assert digest(self.host) == (releases / f"host{n}.sha256").read_text().strip()
        self.installed(n)
        print(f"  Loaded {version(n)} via {mode}, verified executable and profile")
        return int(argc)

    def launch(self, n, *args, handler=False):
        self.process = self.start(*args, handler=handler)
        self.loaded(n)

    def quit(self):
        # Wait on the specific process that passed the packaged launch checks.
        fd = os.pidfd_open(self.pid)
        try:
            assert Path(f"/proc/{self.pid}/exe").readlink() == self.host
            if wayland or self.name == "signal":
                signal.pidfd_send_signal(fd, signal.SIGTERM)
            else:
                # Ask the actual GTK window to close, as a window manager would.
                from Xlib import display, X, protocol
                x = display.Display()
                try:
                    pid_atom = x.intern_atom("_NET_WM_PID")
                    delete = x.intern_atom("WM_DELETE_WINDOW")
                    windows = []
                    for w in x.screen().root.query_tree().children:
                        prop = w.get_full_property(pid_atom, X.AnyPropertyType)
                        if (prop and prop.value[0] == self.pid and
                                w.get_attributes().map_state == X.IsViewable and
                                delete in (w.get_wm_protocols() or ())):
                            windows.append(w)
                    window, = windows
                    window.send_event(protocol.event.ClientMessage(
                        window=window, client_type=x.intern_atom("WM_PROTOCOLS"),
                        data=(32, [delete, X.CurrentTime, 0, 0, 0])))
                    x.sync()
                finally:
                    x.close()
            poll = select.poll()
            poll.register(fd, select.POLLIN)
            assert poll.poll(90000 if wayland else 30000), "Desktop did not quit"
        finally:
            os.close(fd)
        status = self.process.wait(timeout=30)
        assert status == 0, status
        self.check()

    def stage(self, n, automatic=False):
        if not automatic:
            self.commands.put("download")
        target = version(self.feed)
        deadline = (150 if wayland else 120) if automatic else None
        self.event(n, "available", target, timeout=deadline)
        self.event(n, "downloaded", target)
        state = self.event(n, "state", "U8")
        assert state["canInstall"] and state["target"] == target
        assert self.downloads[-1] == self.feed
        self.installed(n)
        self.previous(None)

    def confirm(self, n, old):
        self.installed(n)
        self.previous(old)
        self.launch(n)
        self.event(n, "state", "U9")
        self.previous(old)
        self.quit()
        self.installed(n)
        self.previous(None)
        state = self.state()
        assert not state.get("image")
        result = state["result"]
        assert result["word"] == "UPDATED" and result["version"] == version(n)

    def startup(self):
        # A fast server can become ready while WebKit is still opening the
        # startup page. Every launch must reach the site on its first try.
        for _ in range(12):
            self.launch(1)
            self.quit()
            self.installed(1)
            self.previous(None)
        assert not self.downloads

    def migration(self):
        self.launch(0)
        assert self.event(0, "legacy") and self.event(0, "legacy-install")
        assert "not available" in self.event(0, "update-error")["message"]
        self.quit()
        self.installed(0)
        assert not self.downloads
        staged = self.app.with_suffix(".manual")
        shutil.copy2(artifact(1), staged)
        assert digest(staged) == hashes[1]
        staged.replace(self.app)
        for source in (1, 2):
            self.feed = source + 1
            self.launch(source)
            self.stage(source, automatic=True)
            assert not [e for e in self.events if e[1] == "ok"]
            self.quit()
            self.confirm(self.feed, source)
        assert self.downloads == [2, 3]

    def fail_update(self):
        self.launch(1)
        self.stage(1)
        self.quit()
        for _ in range(3):
            self.previous(1)
            assert self.start().wait(timeout=30) == 3
            self.installed(2)

    def recovery(self):
        self.fail_update()
        self.complete_rollback()

    def check_recovery_only(self):
        # The restored host rotates the failed release's log before setup.
        prior = self.data / "logs/web-server.previous.log"
        log = prior.read_text(errors="replace")
        assert "updates: the new release did not run properly: going back" in log
        assert "native auth:" not in log and "startup: main window shown" not in log
        assert not [event for v, event, _ in self.events if v == version(2)]

    def interrupted_rollback(self):
        self.fail_update()
        self.previous(1)

        # The next .2 launch performs the real exchange and restarts.
        # Interrupt the restored .1 before the server or page is ready.
        starts = self.home / "starts"

        def launches():
            return starts.read_text(errors="surrogateescape").splitlines()

        count = len(launches())
        self.env["DESKTOP_REHEARSAL_FAIL_START"] = version(1)
        assert self.start().wait(timeout=30) == 0
        deadline = time.monotonic() + (80 if wayland else 30)
        while time.monotonic() < deadline:
            if self.state()["image"]["restored"]:
                break
            time.sleep(0.1)
        else:
            raise AssertionError("Restored Desktop did not start")
        restarted = launches()[count:]
        assert len(restarted) == 2 and all(row.split("\t")[1] == str(self.app) for row in restarted)
        # The restarted host is a separate process. Its parent exiting does
        # not establish that Desktop itself has finished.
        pid = int(restarted[-1].split("\t")[0])
        try:
            fd = os.pidfd_open(pid)
        except ProcessLookupError:
            pass
        else:
            try:
                poll = select.poll()
                poll.register(fd, select.POLLIN)
                assert poll.poll(30000), "Interrupted Desktop did not exit"
            finally:
                os.close(fd)
        log = self.data / "logs/web-server.log"
        assert "DESKTOP_REHEARSAL_FAIL_START" in log.read_text(errors="replace")
        self.check_recovery_only()
        self.check_interrupted_rollback(1)

        # A second failed .1 start must never swap .2 back into place.
        assert self.start().wait(timeout=30) == 3
        self.check_interrupted_rollback(2)
        self.env.pop("DESKTOP_REHEARSAL_FAIL_START")
        self.complete_rollback(restored=True)

    def check_interrupted_rollback(self, launches):
        self.check()
        assert not [event for v, event, _ in self.events if v == version(1)]
        self.installed(1)
        self.previous(2)
        state = self.state()
        assert (state.get("result") or {}).get("word") != "ROLLED_BACK"
        assert state["image"]["restored"] and state["image"]["rollback_attempts"] == 1
        phase = state["phase"]
        assert phase["phase"] == "watching" and phase["to"] == version(1)
        assert phase["launches"] == launches and phase["ready_at"] is None
        assert self.downloads == [2]

    def complete_rollback(self, *, restored=False):
        self.previous(2 if restored else 1)
        self.launch(1)
        if not restored:
            self.check_recovery_only()
        current = (self.data / "logs/web-server.log").read_text(errors="replace")
        assert "native auth:" in current and "startup: main window shown" in current
        self.event(1, "state", "U9")
        self.previous(2)
        self.quit()
        self.installed(1)
        self.previous(None)
        result = self.state()["result"]
        assert result["word"] == "ROLLED_BACK" and result["version"] == version(2)
        self.launch(1)
        state = self.event(1, "state", "U11")
        assert not state["canInstall"] and state.get("target") is None
        assert {"version": version(2), "sha256": hashes[2]} in self.state()["refused"]
        for command in ("check", "download"):
            self.events.clear()
            self.commands.put(command)
            self.event(1, "ok", command)
            self.event(1, "state-change", "U11")
            assert self.event(1, "update-error")["kind"] == "refused"
            time.sleep(1)
            assert len([e for e in self.events if e[1] == "update-error"]) == 1
            assert not [e for e in self.events if e[1] in ("available", "downloaded")]
            assert self.downloads == [2]
        self.quit()
        self.feed = 3
        self.launch(1)
        self.stage(1)
        self.quit()
        self.confirm(3, 1)
        assert self.downloads == [2, 3]

    def launcher(self):
        # Let Desktop register and check its handler. GIO gets that file
        # directly, so the test does not use the user's default applications.
        self.launch(1)
        self.quit()
        self.launch(1, "localcore6529://navigate/lab", handler=True)
        self.event(1, "navigate", "/lab")
        self.stage(1)
        self.quit()
        self.installed(2)
        self.previous(1)
        self.launch(2, "localcore6529://navigate/second", handler=True)
        self.event(2, "navigate", "/second")
        self.event(2, "state", "U9")
        assert [p for _, e, p in self.events if e == "navigate"] == ["/second"]
        self.quit()
        self.installed(2)
        self.previous(None)
        assert self.downloads == [2]

    def replaced(self):
        self.changed_file(installed=True)

    def restaged(self):
        self.changed_file(installed=False)

    def changed_file(self, *, installed):
        self.launch(1)
        self.stage(1)
        if installed:
            path = self.app
        else:
            path, = self.home.rglob(artifact(2).name)
            assert path.parent.name == "download" and path.resolve().is_relative_to(self.home)
        assert path.is_file() and not path.is_symlink()
        # Model another maintenance operation after Desktop displayed U8.
        replacement = path.with_suffix(".replacement")
        shutil.copy2(artifact(3), replacement)
        os.replace(replacement, path)
        assert not self.event(1, "state", "U14")["canInstall"]
        time.sleep(5.5)  # Desktop spaces out requests from the page.
        self.commands.put("install")
        command, reason = self.event(1, "refusal")
        expected = "differs from the signed release list" if installed else "download changed"
        assert command == "install" and expected in reason, reason
        self.quit()
        current = 3 if installed else 1
        self.installed(current)
        self.previous(None)
        self.launch(current)
        self.quit()
        self.installed(current)
        self.previous(None)
        assert self.downloads == [2]

    def interrupt_promotion(self):
        self.launch(1)
        self.stage(1)
        slot = self.slot()
        assert slot.is_dir() and not slot.is_symlink()
        previous = slot / "previous"
        retained = slot / "retained-1"
        shutil.copy2(artifact(0), previous)
        self.quit()
        self.installed(2)
        self.previous(1)
        assert digest(retained) == hashes[0] and os.access(retained, os.X_OK)
        # Reconstruct the state after file exchange but before Desktop
        # promotes .1 to the rollback file. No power failure is simulated.
        pending = slot / f"exchange-{hashes[1]}-{hashes[2]}"
        previous.rename(pending)
        retained.rename(previous)
        return pending, retained

    def check_saved_pair(self):
        files = list(self.slot().iterdir())
        assert sorted(digest(p) for p in files) == sorted([hashes[0], hashes[1]])
        assert all(os.access(p, os.X_OK) for p in files)

    def supersession(self):
        pending, retained = self.interrupt_promotion()
        self.defer = True
        self.launch(2)
        self.quit()
        self.installed(2)
        assert self.state()["phase"]["phase"] == "watching"
        self.check_saved_pair()
        self.defer = False
        self.launch(2)
        self.event(2, "state", "U9")
        self.previous(1)
        assert not pending.exists() and digest(retained) == hashes[0]
        self.quit()
        self.installed(2)
        self.previous(None)
        self.feed = 3
        self.launch(2)
        self.stage(2)
        self.quit()
        self.confirm(3, 2)
        assert self.downloads == [2, 3]
        assert digest(retained) == hashes[0] and os.access(retained, os.X_OK)

    def promotion_then_rollback(self):
        pending, retained = self.interrupt_promotion()
        for _ in range(3):
            assert self.start().wait(timeout=30) == 3
            self.installed(2)
            self.check_saved_pair()
        assert not pending.exists() and digest(retained) == hashes[0]
        self.complete_rollback()
        assert digest(retained) == hashes[0] and os.access(retained, os.X_OK)

    def sample_host(self):
        process = Path("/proc") / str(self.pid)
        assert (process / "exe").readlink() == self.host
        # After the command name the first field is state (field 3).
        fields = (process / "stat").read_bytes().rsplit(b") ", 1)[1].split()
        cpu = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        rss = int(fields[21]) * os.sysconf("SC_PAGE_SIZE") / 1024**2
        try:
            lines = (process / "io").read_text().splitlines()
            reads = int(dict(line.split(": ") for line in lines)["rchar"])
        except (PermissionError, FileNotFoundError):
            # Some kernels withhold process I/O counters.
            reads = None
        return time.monotonic(), cpu, rss, reads, self.poll_count

    def observe(self, state):
        start, cpu, rss, reads, polls = self.sample_host()
        time.sleep(10)
        end, final_cpu, final_rss, final_reads, final_polls = self.sample_host()
        elapsed = end - start
        read_mib = "unavailable"
        if reads is not None and final_reads is not None:
            read_mib = f"{(final_reads - reads) / 1024**2:.3f}"
        print(f"Desktop {mode} {state} over {elapsed:.2f}s, {final_polls - polls} polls, "
              f"{(final_cpu - cpu) * 100 / elapsed:.2f}% of one core, "
              f"RSS {rss:.1f} to {final_rss:.1f} MiB, rchar {read_mib} MiB")
        self.installed(1)

    def resources(self):
        start = time.monotonic()
        self.launch(1)
        loaded = time.monotonic() - start
        self.observe("idle")
        assert not self.downloads
        start = time.monotonic()
        self.stage(1)
        staged = time.monotonic() - start
        self.observe("ready")
        start = time.monotonic()
        self.quit()
        closed = time.monotonic() - start
        self.confirm(2, 1)
        assert self.downloads == [2]
        print(f"Desktop {mode} including checks, launch {loaded:.3f}s, "
              f"stage {staged:.3f}s, quit and install {closed:.3f}s")

    def settings(self):
        self.env["DESKTOP_REHEARSAL_SETTINGS"] = version(1)
        self.launch(1)
        self.commands.put("disable")
        self.event(1, "ok", "disable")
        del self.env["DESKTOP_REHEARSAL_SETTINGS"]
        self.commands.put("check")
        self.event(1, "available", version(2))
        self.event(1, "state", "U4")
        time.sleep(6)
        assert not self.downloads and self.state(shared=True)["auto"] is False
        self.stage(1)
        self.quit()
        self.installed(1)
        self.previous(None)
        self.launch(1)
        self.event(1, "state", "U8")
        assert self.state(shared=True)["auto"] is False
        self.commands.put("enable")
        self.event(1, "ok", "enable")
        self.quit()
        self.confirm(2, 1)
        assert self.downloads == [2] and self.state(shared=True)["auto"] is True

    def readonly(self):
        self.app = artifact(1)
        assert os.statvfs(self.app.parent).f_flag & os.ST_RDONLY
        self.launch(1)
        self.commands.put("check")
        state = self.event(1, "state", "U14")
        assert not state["canInstall"] and state["target"] == version(2)
        self.quit()
        self.installed(1)
        self.previous(None)
        assert not self.downloads

    def copies(self):
        self.launch(1)
        self.stage(1)
        self.quit()
        first = self.app
        self.previous(1)
        first_state = self.state()
        self.app = first.with_name("Second Desktop.AppImage")
        shutil.copy2(artifact(1), self.app)
        self.launch(1)
        self.stage(1)
        self.quit()
        self.confirm(2, 1)
        self.app = first
        assert self.state()["phase"] == first_state["phase"]
        self.confirm(2, 1)
        assert self.downloads == [2, 2]

    def restart(self):
        self.launch(1, b"localcore6529://navigate/\xff", "localcore6529://navigate/lab")
        self.event(1, "navigate", "/lab")
        self.stage(1)
        self.commands.put("busy")
        self.event(1, "ok", "busy")
        time.sleep(5.5)  # Desktop spaces out requests from the page.
        self.commands.put("install")
        refusal = self.event(1, "refusal")
        assert refusal[0] == "install" and "Saving a synthetic draft" in refusal[1]
        self.installed(1)
        self.previous(None)
        self.commands.put("clear")
        self.event(1, "ok", "clear")
        time.sleep(5.5)
        old_pid = self.pid
        self.events.clear()
        self.commands.put("install")
        assert self.loaded(2) == 0 and self.pid != old_pid
        self.event(2, "state", "U9")
        assert not [e for e in self.events if e[1] == "navigate"]
        self.previous(1)
        self.quit()
        self.installed(2)
        self.previous(None)
        assert self.state()["result"]["word"] == "UPDATED"

    def signal(self):
        self.launch(1)
        self.stage(1)
        self.quit()
        self.confirm(2, 1)

    def retry(self):
        self.launch(1)
        self.stage(1)
        self.quit()
        assert self.downloads == [2, 2] and self.resumed
        self.confirm(2, 1)

    def corrupt(self):
        self.launch(1)
        self.commands.put("download")
        error = self.event(1, "update-error")
        assert error["kind"] == "download" and "SHA-256" in error["message"]
        self.quit()
        self.installed(1)
        self.previous(None)
        assert self.downloads == [2, 2] and not self.state()["ready"]

    def interrupt_after_download(self):
        self.launch(1)
        self.stage(1)
        # Abrupt loss of the running host before a normal quit.
        fd = os.pidfd_open(self.pid)
        try:
            assert Path(f"/proc/{self.pid}/exe").readlink() == self.host
            signal.pidfd_send_signal(fd, signal.SIGKILL)
        finally:
            os.close(fd)
        assert self.process.wait(timeout=30) != 0
        self.installed(1)
        self.previous(None)

    def interruption(self):
        self.interrupt_after_download()
        self.launch(1)
        self.event(1, "state", "U8")
        self.quit()
        self.confirm(2, 1)
        assert self.downloads == [2]

    def revoked(self):
        # Start a fresh host so this check fetches the replacement list.
        self.interrupt_after_download()
        self.manifest = f"feed{self.name}"
        self.launch(1)
        self.event(1, "state", "U8")
        self.events.clear()
        self.commands.put("check")
        self.event(1, "ok", "check")
        if self.name == "unsafe":
            assert self.event(1, "update-error")["kind"] == "refused"
            self.event(1, "state", "U3")
        else:
            self.event(1, "state", "U1")
        assert self.manifest in self.signatures
        self.commands.put("install")
        command, reason = self.event(1, "refusal")
        expected = "unsafe" if self.name == "unsafe" else "no newer version"
        assert command == "install" and expected in reason, reason
        self.quit()
        self.installed(1)
        self.previous(None)
        assert self.downloads == [2]
        assert not [e for e in self.events if e[1] in ("available", "downloaded")]

    def unsafe(self):
        self.revoked()

    def withdrawn(self):
        self.revoked()

    def nohealth(self):
        self.launch(1)
        self.stage(1)
        self.quit()
        self.defer = True
        self.launch(2)
        time.sleep(1)
        assert not [e for e in self.events if e[1] == "ready"]
        self.quit()
        phase = self.state()["phase"]
        assert phase["phase"] == "watching" and phase.get("ready_at") is None
        self.defer = False
        self.confirm(2, 1)


@contextmanager
def profile_directory():
    directory = Path(tempfile.mkdtemp())
    try:
        yield directory
    finally:
        # After a restart the new AppImage runtime is not the original
        # subprocess. Its FUSE mount can outlive the last GTK process.
        if mode == "fuse":
            tmp = directory / "home/.tmp"
            limit = time.monotonic() + 15
            while any(p.is_mount() for p in tmp.glob(".mount_*")):
                if time.monotonic() >= limit:
                    raise RuntimeError("Desktop left an AppImage mounted after shutdown")
                time.sleep(0.1)
        shutil.rmtree(directory)


def rehearse(name):
    print(f"START {mode} {name}")
    with profile_directory() as directory, Server(("127.0.0.1", 42871), Handler) as server:
        case = Case(name, directory)
        server.case = case
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            getattr(case, name)()
            case.check()
        except Exception:
            print("Bridge events:", case.events[-12:])
            print("Last Desktop messages:")
            for path in (case.log, case.data / "logs/web-server.log"):
                if path.is_file():
                    lines = path.read_text(errors="replace").splitlines()
                    print("\n".join(lines[-12:]))
            raise
        finally:
            server.shutdown()
    print(f"PASS {mode} {name}, downloads {case.downloads}")


def connect_wayland_guest():
    """Use the regular test user's compositor in a disposable VM with no NIC."""
    if os.getuid() == 0 or os.environ["HOME"] != os.environ["TMPDIR"]:
        raise RuntimeError("Use a regular test user with HOME and TMPDIR set to the test directory")
    if any((dev / "device").exists() for dev in Path("/sys/class/net").iterdir()):
        raise RuntimeError("Run in a disposable guest without a network adapter")
    runtime = Path("/run/user") / str(os.getuid())
    bus = runtime / "bus"
    for _ in range(140):
        sockets = [p for p in runtime.glob("wayland-*") if p.is_socket()]
        if len(sockets) == 1 and bus.is_socket():
            os.environ.update(XDG_RUNTIME_DIR=str(runtime), WAYLAND_DISPLAY=sockets[0].name,
                              GDK_BACKEND="wayland", XDG_SESSION_TYPE="wayland",
                              DBUS_SESSION_BUS_ADDRESS="unix:path=" + str(bus),
                              WEBKIT_DISABLE_DMABUF_RENDERER="1")
            print("Wayland guest. Quit requests use SIGTERM.")
            return
        time.sleep(1)
    raise RuntimeError("Expected one Wayland compositor and a session bus")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without Python optimization to enforce checks")
    mode = sys.argv[1]
    assert mode in ("fuse", "extract")
    releases = Path(sys.argv[2]).resolve()
    hashes = [digest(artifact(n)) for n in range(4)]
    scenarios = ("startup", "signal", "readonly", "restart", "copies", "retry", "corrupt",
                 "interruption", "withdrawn", "unsafe", "nohealth", "settings", "recovery", "migration")
    extended = ("replaced", "restaged", "supersession", "promotion_then_rollback",
                "interrupted_rollback", "launcher", "resources")
    wayland = sys.argv[3:4] == ["--wayland"]
    if wayland:
        selected = tuple(sys.argv[4:]) or scenarios
        if not set(selected).issubset(scenarios + extended):
            raise SystemExit("Unknown Wayland test scenario")
        connect_wayland_guest()
        scenarios = selected
    elif sys.argv[3:] == ["--extended"]:
        scenarios = extended
    elif len(sys.argv) != 3:
        raise SystemExit("Expected launch mode and releases directory")
    for scenario in scenarios:
        rehearse(scenario)
