# Desktop updates

Desktop reads the [release list](https://6529.io/desktop/releases.json)
to find builds for its platform and channel. The [download page](https://6529.io/desktop)
shows the versions offered for manual installation.

Starting with RC11, Desktop uses [6529 Updater](https://github.com/6529-Collections/6529-updater)
to select the package and check its size and digest. Desktop verifies
the signed release list and decides when to install an update.

## What the app does

The [update checker](../src-tauri/src/updates/check.rs) evaluates the list,
the verified copy held locally and the current time. The app checks the
[signatures](../src-tauri/src/updates/sig.rs) before using the release
records. A signature failure stops that check.

The verified local list sets a lower bound on the sequence number Desktop
accepts. If the local copy is lost, the app loses that history. A cached
list must pass verification again when the app reads it.

Desktop checks the same release rules before it offers a download or
installs one. The list must include the running version. The newest version
on the channel must meet the minimum version, have exactly one matching
installer and carry no unsafe flag. A list more than 30 days old or more
than one day ahead of the computer clock cannot recommend a release.
These rules also cover manual Linux downloads.

During a session, Desktop fetches the release list at most once every ten
minutes. Check for updates can reuse that answer. Restart and quit verify
the signed list on disk again. If the publisher withdraws a version or marks
it unsafe, a computer can still install it until it receives the newer list
or the stored list expires.

If Desktop cannot read its update settings, it pauses automatic installs.
Windows verifies the recovery installer before offering a restart when
an update supports rollback. On macOS the exchange keeps the previous app
in place for recovery. Desktop checks the app again after either exchange.

Desktop checks startup after an update and after restoring a previous
release. The main page must load and the website must register its
navigation controls. A clean quit after that point or two minutes on the
working page complete the check.

When a rollback succeeds, the failed version hands control to the saved
copy before opening the wallet, website or engine.
The restored version runs its own check. On Windows and macOS,
`0.1.0-rc.10` records the rollback as soon as it starts.

If a Mac reports an error during the exchange, quit and reopen Desktop.
Desktop keeps the saved app and checks which version opens before it
confirms the update or retries the installation. If a different account
installed the app, Desktop checks both its own recovery folder and the folder
beside the app. If neither saved copy verifies or both match, keep the
files and reinstall a verified release manually.

## Which builds install updates

| Build | Behavior |
| --- | --- |
| Default developer build | The updater features are off. |
| Linux x86-64 release | Desktop can update a personal AppImage in place. Other installations use the download page. |
| Windows and macOS releases | The app can download a matching installer and check it before installation. |
| Rehearsal | The test build accepts a separate test series. Keep it out of public releases. |

[The Cargo manifest](../src-tauri/Cargo.toml) defines the feature sets.
[The installer](../src-tauri/src/updates/auto.rs) applies the release policy
and checks the downloaded file. A digest match alone cannot authorize a
release. If a check fails, keep the existing installation and consult the
download page for the current release.

### Updating an AppImage

Open the AppImage from a folder you own. The file and folder must allow
only you to make changes. If Desktop says the folder needs to be
writable, check the permissions on both the folder and the file. You
need permission to write to the folder and run the file. A shared
folder that lets other people write to it cannot update in place.
For a managed installation, ask the administrator to update it.

Desktop checks the size and SHA-256 of both
the installed file and the download against the signed list. You can
choose the filename before the update. Keep the same path until Desktop
finishes checking the new version. A launcher that points to this file
continues to work.

Desktop exchanges the two files in one operation and checks both again.
Keep the hidden `.6529-update-...` folder beside the AppImage until the new
version opens the main page and passes the startup check. Desktop can
restore the previous file after repeated failed starts if the verified
list still permits it. If the program cannot start at all or the drive
cannot exchange files, use the [download page](https://6529.io/desktop).

If a newer update replaces an unconfirmed release, the hidden folder can
also contain up to three older files named `retained-1` to `retained-3`.
Keep these files until a working version opens. If the folder reaches that
limit, install the latest supported version from the download page.
Do not open a saved file based on its name alone.

RC10 and earlier Linux builds only show a download link. Download the
new AppImage manually, quit the old version and open the new file.
Starting with RC11, eligible AppImages can install later updates in place.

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

The [updater source](../crates/updater-6529/) that Desktop compiles is
part of this repository. Run `python3 -IB crates/updater-6529/verify.py`
from the repository root to check the files and Cargo lockfile against
the [recorded hashes](../crates/updater-6529/UPSTREAM).

[The checks workflow](../.github/workflows/checks.yml) runs the default
build and the `update-feed` and `auto-install` configurations. It runs the
update tests separately for `rehearsal`. These tests use fixtures. They
do not publish a release or sign a production installer.

For a release review, check [the release evidence](release-checklist.md)
against the exact build and the website revision it includes.
