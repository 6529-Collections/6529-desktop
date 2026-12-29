# Navigation and the desktop bridge

Desktop opens the bundled site at the local origin selected for the profile. A link can appear inside the window without gaining permission to call a native command.

## Navigation

[The window](../src-tauri/src/window.rs) keeps the main document on the app origin. It hands ordinary external web links to the system browser. The [external link handler](../src-tauri/src/bridge/external.rs) checks the destination before asking the operating system to open it.

For an incoming app link, [the deep link handler](../src-tauri/src/deeplink.rs) decides which component receives it. A [wallet response](wallet-forwarding.md) goes to the pending wallet request.

## Embedded pages

The [standalone Desktop policy](../web/desktop-csp.cjs) keeps the HTTPS sources listed in the website’s `frame-src` directive. It excludes the local app origin. Assembly stops if the website omits `frame-src`. Desktop does not inherit frame permissions from `child-src` or `default-src`. Without an HTTPS source, it sets `frame-src 'none'`. A route can restrict frames further. Keep untrusted inline documents in a sandbox without same-origin access.

On Linux, WebKitGTK can report a navigation before it identifies the target frame. Desktop allows the navigation check for `data:`, `blob:` and `about:srcdoc` only when the [response guard](../src-tauri/src/window.rs) is ready. The guard blocks those destinations in the main frame. The content policy still applies to embedded pages.

## Native commands

The [initialization scripts](../src-tauri/bridge-js) install the bridge only in the top document at the selected HTTP localhost port. The host registers commands in [lib.rs](../src-tauri/src/lib.rs). [The runtime capability](../src-tauri/capabilities-runtime/main-window.json) grants permissions to the main window for the exact origin, including its port.

Every route on that origin has the same native permissions. A script that runs in the page can call the same commands as the website. The startup and error pages use a separate origin. They have no wallet access.

The host checks origin. It cannot distinguish a same-origin frame from the top document by origin alone. A same-origin frame can reach the parent’s bridge. Serve only trusted content from the app origin.

A cross-origin frame on Windows can see WebView2 messaging objects. Native command permission still depends on the caller’s origin. Do not grant general filesystem or shell access to the page.

## Opening browser links

The bridge counts the entire link against its 32 KiB limit before trimming surrounding whitespace. It accepts HTTP and HTTPS links with a host and no credentials.

Desktop can open three external links in five seconds. The default browser and the named browsers share this limit. If you see a notice, wait five seconds and open the link again. Desktop does not queue it.

## Confirming a request

When you create a sign-in code, Desktop opens a system dialog. Check the account and the type of device. The dialog also says whether the code includes your encrypted device setup. Anyone with the code can sign in to that account. Cancel if you did not request the code.

In builds with automatic updates, Desktop also asks you to confirm before it turns off either update setting. The dialog lists both settings and shows the proposed changes. If you cancel or close the dialog, both settings stay as they were.

## Checking a change

Use the [sample site](dev.md) and its [frame test](../dev/fake-web/frames.html). Check a top-level call, a cross-origin frame and a navigation away from the app origin. The cross-origin document must not gain the main document’s permissions. Test each target webview separately.

Run [the bridge tests](../tests/bridge) for changes to the host channel, wallet, history or window controls. The JavaScript tests do not replace a platform check in the actual webview.
