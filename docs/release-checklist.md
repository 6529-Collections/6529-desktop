# Desktop release checks

A Desktop release combines the native app, a specific website build, Node.js and 6529 Core. A passing pull request checks the source. It cannot establish which files a particular installer contains.

## Source and inputs

1. Match the version in [Cargo.toml](../src-tauri/Cargo.toml) with [tauri.conf.json](../src-tauri/tauri.conf.json) and the release record.
2. Record the source commit, website commit and bundle digest. Check the app’s network selection against the intended release.
3. Review [6529 Client](https://github.com/6529-Collections/6529-client) for this release, even if you intend to keep the previous version. Compare the previous Desktop tag with the public Client changes through the commit you reviewed. Check the service, signer, storage format and upgrade behavior.
4. Commit the [Client review](../engine/CLIENT-REVIEW.json) with the Desktop version. Record the previous Desktop version and Client pin, the public repository ID, the tip of `main` you reviewed, the selected commit, its tree, version and archive digest. Set `decision` to `update` or `retain` and explain why in `reason`. A new commit counts as an update even when the Client version number stays the same.
5. On each platform, compare the [Client pin](../engine/ENGINE.pin) with the [source archive](../packaging/linux/release-inputs.pin). Check the runtime against the [Node pin](../packaging/node.pin). Run the [Client checks](engine.md#check-the-client). Stop on any discrepancy.

Build from a clean checkout. Compare the website commit, build ID, wallet fixtures and bundle digest across all three platforms. Check the Node.js version inside each package against the pin. Match each installer and its digest to `components_by_installer` in `release.json`. Follow `source_url` to confirm the public Desktop commit.

## Packaging

Check the [package layout](packaging.md) on each supported system. Test a clean install, an upgrade from the previous version and a normal quit. Confirm that the profile opens on the same local origin after the upgrade. Run the [service and signer checks](engine.md#check-the-client) on the installed pair after both the clean install and the upgrade. Check platform signatures where the installer uses them.

Check the build with its actual update channel, either `stable` or `test`. A rehearsal uses separate test inputs. Never submit a rehearsal build for release.

Run the [language picker checks](language-picker-checks.md) after both the clean install and the upgrade. Record results separately for each platform and architecture.

### Verify the final macOS disk image

After assembly, copy `release.json` and both final disk images to a folder on a Mac. Use the SHA-256 of `release.json` from the original assembly output. Keep that value separate from the files you transfer. From the reviewed Desktop checkout, run the [Mac verifier](../packaging/macos/verify_release.py).

```sh
python3 -I packaging/macos/verify_release.py RELEASE_DIR RELEASE_JSON_SHA256
```

The verifier matches both filenames to the same bytes, checks Gatekeeper and the stapled ticket, then mounts the image read-only. It checks the app’s identity, signature, Gatekeeper assessment and both architectures. Stop on any failure. Record the result and the digests with the release checks. Test first launch on Intel and Apple silicon separately.

## Publication

Only the release owner can authorize publication. The signing process and access to the release inputs stay outside this repository. A source merge does not sign or distribute a build.

After publication compare the version, file size and digest for each platform on the [download page](https://6529.io/desktop) with the approved files. Check [the update behavior](updates.md) on the prior version. If the list or an installer fails verification, stop distribution and notify the release owner through the [reporting process](../SECURITY.md).
