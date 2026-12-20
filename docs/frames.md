# Navigation and the desktop bridge

Desktop opens the bundled site at the local origin selected for the profile.
A link can appear inside the window without gaining permission to call a
native command.

## Navigation

[The window](../src-tauri/src/window.rs) keeps the main document on the app
origin. It hands ordinary external web links to the system browser. The
[external link handler](../src-tauri/src/bridge/external.rs) checks the
destination before asking the operating system to open it.

For an incoming app link, [the deep link handler](../src-tauri/src/deeplink.rs)
decides which component receives it. A [wallet response](wallet-forwarding.md)
goes to the pending wallet request.

## Native commands

The [initialization scripts](../src-tauri/bridge-js) install the bridge in
the top document. The host registers commands in [lib.rs](../src-tauri/src/lib.rs).
[The runtime capability](../src-tauri/capabilities-runtime/main-window.json)
grants permissions to the main window for the exact origin, including its port.

Every route on that origin has the same native permissions. A script that
runs in the page can call the same commands as the website. The startup
and error pages use a separate origin. They have no wallet access.

The host checks origin. It cannot distinguish a same-origin frame from the
top document by origin alone. A same-origin frame can reach the parent’s
bridge. Serve only trusted content from the app origin.

A cross-origin frame on Windows can see WebView2 messaging objects.
Native command permission still depends on the caller’s origin.
Do not grant general filesystem or shell access to the page.

## Checking a change

Use the [sample site](dev.md) and its [frame test](../dev/fake-web/frames.html).
Check a top-level call, a cross-origin frame and a navigation away from the
app origin. The cross-origin document must not gain the main document’s
permissions. Test each target webview separately.

Run [the bridge tests](../tests/bridge) for changes to the host channel,
wallet, history or window controls. The JavaScript tests do not replace
a platform check in the actual webview.
