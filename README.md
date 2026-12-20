# 6529 Desktop

6529 Desktop runs [6529.io](https://6529.io) in a desktop window on Windows, macOS and Linux.
You can read and post in Waves, follow network decisions and vote.

[Download 6529 Desktop](https://6529.io/desktop) for the current release candidate,
system requirements and known issues. Linux builds do not support calls.

## What runs on your computer

The app starts a local web server and opens the bundled website in a system webview.
The website calls Rust commands to open links, show notifications and handle sign-in.
The [bridge](docs/frames.md) restricts those commands to the main window’s top-level
document at the app’s exact origin.

Each release bundles a specific revision of the website. Deploying a change to
6529.io does not update an installed copy of Desktop.

## Build the host

Install the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your
system and the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml).
From the repository root, run the following commands.

```sh
cd src-tauri
cargo build --locked
cargo test --locked
```

The debug build produces `desktop-6529` or `desktop-6529.exe` in Cargo’s
`debug` directory. [Run it with the sample website](docs/dev.md) to test the
host without a wallet, a production account or a copy of 6529 Core.

The release packages also include Node.js, the website bundle and a separate
[6529 Core process](docs/engine.md). Access to the Core source requires separate permission. Building the
host here does not reproduce the signed installers.

## Source map

| Directory | What it contains |
| --- | --- |
| [src-tauri/src](src-tauri/src) | Rust host, windows, child processes and updates |
| [src-tauri/bridge-js](src-tauri/bridge-js) | JavaScript that connects the website to the [Rust commands](src-tauri/src/bridge) |
| [web](web) | Scripts that build and serve the [website](https://github.com/6529-Collections/6529seize-frontend) |
| [engine](engine) | The Core revision and its build script |
| [packaging](packaging) | Platform installers and release checks |
| [dev](dev) and [tests](tests) | Sample pages, inspection tools and tests |

## Contributing

[Build and test a change](CONTRIBUTING.md) or [review a pull request](REVIEWING.md).
[Report a security issue privately](SECURITY.md).
