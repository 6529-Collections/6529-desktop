# Desktop updates

Desktop reads the [release list](https://6529.io/desktop/releases.json)
to find builds for its platform and channel. The [download page](https://6529.io/desktop)
shows the versions offered for manual installation.

## What the app does

The [update checker](../src-tauri/src/updates/check.rs) evaluates the list,
the verified copy held locally and the current time. The app checks the
[signatures](../src-tauri/src/updates/sig.rs) before using the release
records. A signature failure stops that check.

The verified local list sets a lower bound on the sequence number Desktop
accepts. If the local copy is lost, the app loses that history. A cached
list must pass verification again when the app reads it.

The app treats a list more than 90 days old as stale. It cannot use that
list to tell you that your app is current. Automatic installation has a
shorter window. It rejects a list more than 30 days old or more than one
day ahead of the computerâ€™s clock. The app checks the list again before
recovering from a failed start.

## Which builds install updates

| Build | Behavior |
| --- | --- |
| Default developer build | The updater features are off. |
| Linux release | The app checks for an AppImage and directs you to the download page. |
| Windows and macOS releases | The app can download a matching installer and check it before installation. |
| Rehearsal | The test build accepts a separate test series. Keep it out of public releases. |

[The Cargo manifest](../src-tauri/Cargo.toml) defines the feature sets.
[The installer](../src-tauri/src/updates/auto.rs) applies the release policy
and checks the downloaded file. A digest match alone cannot authorize a
release. If a check fails, keep the existing installation and consult the
download page for the current release.

## Public verification keys

The host checks the release list against public keys built into Desktop.
The [key tests](../src-tauri/src/updates/tests.rs) compare these values
with the host and the release tooling.

| Release key | Public value |
| --- | --- |
| SEC1 uncompressed | `04ce7d543fd0fc2711b58d2a43984977e08493da4cb3ab6cd73290ae6d3917bebb02182f0c54c07a985ff0e7463fb92e9fd339963e95c94d5ac1f278dfc85a2992` |
| SEC1 compressed | `02ce7d543fd0fc2711b58d2a43984977e08493da4cb3ab6cd73290ae6d3917bebb` |
| Ethereum address | `0xf91Ed41FE48448395Ac484f678a2E52fA922d055` |
| ML-DSA-87 key ID | `0xcdf7fa6ca156f0ad41a782424ca1fb5ef843c30c` |
| SHA-256 of the ML-DSA-87 public key | `b038c24336e7d147a46844669fa2dd440c0cbc0cb2d55c7ac4ddc1669669667e` |

The public [ML-DSA-87 key](../src-tauri/src/updates/keys/releases-pq.ml-dsa-87.hex)
corresponds to `alias/6529-desktop-releases-pq`. A key identifier alone
does not establish that a release carries a valid signature.

## Tests

[The checks workflow](../.github/workflows/checks.yml) runs the default
build and the `update-feed` and `auto-install` configurations. It runs the
update tests separately for `rehearsal`. These tests use fixtures. They
do not publish a release or sign a production installer.

For a release review, check [the release evidence](release-checklist.md)
against the exact build and the website revision it includes.
