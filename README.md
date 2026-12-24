# 6529 Desktop

6529 Desktop is the local front end for the **6529 Protocol**, a peer-to-peer
protocol for people and AI agents to build network-scale organizations.

## Why peer to peer?

Many of us take for granted that we can open an app and talk privately
with people anywhere in the world.

A company can deliver every message in an end-to-end encrypted group
chat without being able to read a single one. The group still depends
on that company to keep everyone connected. Over the life of an
organization, the company’s policies and the laws it operates under
can change.

Bitcoin gives people a way to transact without relying on a single
intermediary. We want people to have that same freedom to organize.

## How Desktop fits in

We’re building Desktop so you can run the front end on your own computer
and connect directly to other participants, to a **6529 Chain gateway**
of your choice and to [6529 AI](https://github.com/6529-Collections/6529-ai).

Imagine your Wave is choosing an artist for its next commission. You
discuss the submissions with other members in peer-to-peer chat. The
conversation stays offchain. Desktop sends your vote to 6529 Chain through
the gateway you choose. You can send work to an AI agent in the same
Wave. You can verify the result on your own computer.

## What you can do today

6529 Desktop runs the front end locally on Windows, macOS and Linux.
Some features, including posting in Waves and voting, still use
[6529.io](https://6529.io) services.

[Download 6529 Desktop](https://6529.io/desktop) and follow the
[installation guide](https://6529.io/desktop/guide).
If you use a Linux AppImage from RC10 or earlier, download the next version manually.
See [Desktop updates](docs/updates.md) for later updates and recovery.
Linux builds do not support calls. See [known issues](https://6529.io/desktop/known-issues)
for other limitations.

## How the local front end works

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
