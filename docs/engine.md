# 6529 Core in Desktop

Desktop starts 6529 Core as a separate process. A missing engine leaves the
window and web server available. The sample website works in this state.

## Files and versions

The [engine pin](../engine/ENGINE.pin) records the Core version and revision.
The [build script](../engine/build-engine.sh) requires a separate checkout
of that revision. This repository contains the host side of the connection.
The engine source and the release binaries are separate.

An installed app looks for `c6529` in its engine resources. Windows adds
`.exe`. The companion `client-signer` executable belongs next to it.
A debug build can use `DESKTOP_ENGINE` to select a local executable.

## Startup

1. The [host](../src-tauri/src/engine.rs) checks the executable’s version.
2. The [supervisor](../src-tauri/src/engine/supervisor.rs) starts the
   service and waits for its [ready message](../src-tauri/src/engine/ready.rs).
3. The [client](../src-tauri/src/engine/client.rs) checks health over a local
   connection. The supervisor delays retries when the process exits.
4. On exit the host [stops the child processes](child-lifeline.md).

## Status in the window

The page reads `window.api.getEngineStatus()` and listens for changes
with `window.api.onEngineStatusChange`. The returned unsubscribe function
stops the listener. Check `available` and `running` separately. The binary
can be present while the service is restarting.

The [process tests](../src-tauri/src/engine/tests_real.rs) exercise the
supervisor with a stand-in executable. They do not test a production Core
service.
