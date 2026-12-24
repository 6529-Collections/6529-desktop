# Build and run the Desktop host

The sample website runs locally. You can test window controls, navigation and
the JavaScript bridge without building 6529.io or starting 6529 Core.

## Prerequisites

Install [Rust with rustup](https://rustup.rs/) and
[the Tauri prerequisites for your operating system](https://v2.tauri.app/start/prerequisites/).
The [toolchain file](../rust-toolchain.toml) selects Rust 1.96.0, rustfmt and Clippy.
On Windows use the MSVC toolchain and WebView2. macOS uses WKWebView.
Linux needs WebKitGTK 4.1 and GTK 3. The [Linux checks](../.github/workflows/linux.yml)
list the Ubuntu packages.

Install Node.js and put it on your path. The [runtime pin](../packaging/node.pin)
gives the version that ships with the app. The sample site needs no npm packages.

## Build

Start at the repository root.

```sh
cd src-tauri
cargo build --locked
cargo test --locked
```

Cargo writes the executable to `target/debug` under `src-tauri` unless
you set `CARGO_TARGET_DIR`. The default build uses the development app
identifier and leaves automatic installation off.

## Run the sample website

Use a new instance name to keep test data separate. Stay in `src-tauri`.
On Windows, use PowerShell.

```powershell
$env:DESKTOP_WEB_DIR = (Resolve-Path ../dev/fake-web).Path
$env:DESKTOP_INSTANCE = "sample"
cargo run --locked
```

On macOS or Linux, set the same two variables for the command.

```sh
DESKTOP_WEB_DIR=../dev/fake-web DESKTOP_INSTANCE=sample cargo run --locked
```

The window displays **6529 Desktop fake web**. Close the window to stop
the app and the local server. In PowerShell, close the shell after the test
so the next launch does not inherit the sample settings.

## Launch settings

Only debug builds with the development identifier `io.6529.desktop.dev`
read the settings below. Desktop checks the identifier before it adds the
instance name. Use a website and a Node.js executable you trust. The main
page can call [native commands](frames.md).

| Setting | Effect in a development debug build |
| --- | --- |
| `DESKTOP_INSTANCE` | Gives the test instance its own app data and port record. |
| `DESKTOP_WEB_DIR` | Selects the website directory, including the runtime settings for native sign-in. |
| `DESKTOP_NODE` | Selects the Node.js executable. Without it, Desktop tries bundled Node.js first and then searches your path. |
| `DESKTOP_API_ENDPOINT` | Selects the API for native sign-in. Use HTTPS or a local loopback address for HTTP. |

Release builds ignore all four settings. They require the bundled website
and Node.js. Native sign-in uses the bundled API settings and defaults to
`https://api.6529.io` when the runtime file is unavailable.

Desktop starts the server with a fresh environment. It supplies the
loopback address, port, website directory, production mode, telemetry
setting and [shutdown signal](child-lifeline.md). It also supplies the
public signer address when available and the Windows directory on Windows.

## Startup problems

| Symptom | What to check |
| --- | --- |
| Missing server | `DESKTOP_WEB_DIR` must contain [server.js](../dev/fake-web/server.js). |
| Missing Node.js | For the sample site, check your path or set `DESKTOP_NODE` to the executable. |
| Port already in use | Close the program holding the saved port and reopen Desktop. |
| Core unavailable | The [engine](engine.md) is optional for this test. |

The webview associates sign-in and chat data with its origin. On first use,
Desktop tries port 6529, then an available port from 3000 to 8000. Later
launches reuse the selected port. Keep both port records in the app data
folder. Deleting them can cut off access to the original profile.

The host writes startup events and the server’s output to `web-server.log`
in the app log directory. The previous run goes to `web-server.previous.log`.
Remove personal data before sharing any excerpt.

## Additional checks

[Contributing](../CONTRIBUTING.md) lists the local checks. The [bridge
policy](frames.md) covers frames and navigation. The [parity tests](parity.md)
compare an assembled app with the website. Those tests need a real web bundle.
