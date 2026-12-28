# Desktop packages

The installer combines the native host with a Node.js runtime, a website bundle and a separate 6529 Core build. You can [build the development host](dev.md) without the release inputs.

## Inputs

| Input | Source |
| --- | --- |
| Desktop version | [Rust package](../src-tauri/Cargo.toml) and [Tauri configuration](../src-tauri/tauri.conf.json) |
| Node.js | [Versions and platform digests](../packaging/node.pin) |
| Website | [Frontend build and assembly](web-main.md) |
| Image processing | [Platform packages](../packaging/sharp.pin) |
| 6529 Core | [Engine pin](../engine/ENGINE.pin) |

The public checks build the [reviewed Client and signer](engine.md#check-the-client). The [Windows](../packaging/windows/qualify.ps1) and [Mac](../tests/macos/packaged.py) tests start with a sample site and no Client. They install both programs in the next build and check their contents and behavior after an upgrade, a failed start and recovery.

[The release driver](../packaging/release-signed.sh) combines the Windows, macOS and Linux build records. The Windows and macOS signing steps run separately from the public checks. The driver checks the finished files and records their digests, source and component versions in `release.json`.

## Windows

[The Windows packager](../packaging/build-windows.sh) builds a 64-bit installer. [Installer hooks](../packaging/windows/installer-hooks.nsh) handle the app during installation and removal. Test upgrades with Desktop running as well as after it has quit.

## macOS

[The Mac packager](../packaging/build-macos.sh) builds the disk image. The universal app includes both Apple silicon and Intel code. [The Mach-O reader](../packaging/macos/macho.py) checks the executable architectures. Test first launch on macOS before approving the package.

## Linux

[The Linux packager](../packaging/build-linux.sh) produces an x86-64 AppImage. [The Linux test](../packaging/linux/test-appimage.sh) runs a development AppImage on a virtual display with the sample site. It does not test the signed-in website or Core. Linux releases do not support calls.

## Release review

Use [the checklist](release-checklist.md) to compare inputs and the [update behavior](updates.md) to check installation. The public workflows do not sign, upload or distribute production installers.
