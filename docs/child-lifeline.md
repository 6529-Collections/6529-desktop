# Child process shutdown

The [local server](../src-tauri/src/web_server.rs) and [Core](engine.md)
run in separate process trees. The host stops both when the app exits.

## Windows

A Windows job object holds each tree. The operating system terminates its
members when the last handle to the job closes. This covers a host crash
as well as an ordinary window close.

## macOS and Linux

Each child has a process group. During normal shutdown the host sends
`SIGTERM` to the group, then `SIGKILL` if the group is still running
after three seconds. [Signal handling](../src-tauri/src/signals.rs)
also requests shutdown when the host receives a termination signal.

A separate watchdog watches a pipe from the host. If the host disappears,
the pipe closes and the watchdog stops the group.

## Web server input

When the host sets `DESKTOP_STDIN_LIFELINE=1`, the server watches its
standard input. End of input means the host has closed its end of the
pipe. The server exits even if it still has open requests.

The [sample server](../dev/fake-web/server.js) and the [bundled server](../web/server.js)
implement this behavior. A server started independently must still run with
closed standard input when the variable is absent. The [server tests](../web/server.test.mjs)
exercise that distinction.
