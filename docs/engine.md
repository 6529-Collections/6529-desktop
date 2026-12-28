# 6529 Core in Desktop

Desktop starts 6529 Core as a separate process. A missing engine leaves the window and web server available. The sample website works in this state.

## Files and versions

The [Client repository](https://github.com/6529-Collections/6529-client) supplies the service and signer. The [engine pin](../engine/ENGINE.pin) selects their version and commit together. Desktop records its decision for each release in the [Client review](../engine/CLIENT-REVIEW.json). Two revisions can report the same version, so compare the full commit as well.

An installed app looks for `c6529` in its engine resources. Windows adds `.exe`. The companion `client-signer` executable belongs next to it. A debug build can use `DESKTOP_ENGINE` to select a local executable.

## Check the Client

Follow the [release checklist](release-checklist.md#source-and-inputs) for each Desktop version. From the Desktop checkout, run the following commands with Git, Python 3 and the pinned Rust toolchain. Choose a new output directory outside the checkout.

```sh
python3 -IB packaging/client_review.py --public
bash engine/build-reviewed.sh /path/to/new-directory
python3 -IB packaging/test_client_pair.py /path/to/new-directory
```

The [review check](../packaging/client_review.py) compares the prior tag with the review, verifies the identity of the public repository and checks the selected revision against its history. It checks the tree, the service and signer versions in Cargo and the SHA-256 of the source archive. To save that archive for a separate build, run `python3 -IB packaging/client_review.py --archive client.tar` with a new filename.

The [pair test](../packaging/test_client_pair.py) starts the service on the local machine, checks its health, revision and status, then closes its input. It opens an in-memory signer session with a temporary profile, checks the reply and closes the session. It repeats both checks. To test a package, pass the directory containing the installed programs.

A source change can precede the next Desktop version. Leave `desktop_version` set to `null` only during that review. To try the pending pin, append `--candidate` to the review and build commands. Production packaging requires a decision for the new version. Before signing, the release script checks the build record against the committed review. The release list check also compares the Client and Desktop revisions for each installer.

For pull requests, the required Linux Rust job checks the public repository ID once before checkout. Each platform checks the previous tag, Git history, tree, versions and archive digest when it builds the candidate. To check the repository ID locally as well, run `python3 -IB packaging/client_review.py --candidate --public`. Release builds, signing and updates always check the repository ID when they verify public source.

## Startup

1. The [host](../src-tauri/src/engine.rs) checks the executable’s version.
2. The [supervisor](../src-tauri/src/engine/supervisor.rs) starts the service and waits for its [ready message](../src-tauri/src/engine/ready.rs).
3. The [client](../src-tauri/src/engine/client.rs) checks health over a local connection. The supervisor delays retries when the process exits.
4. On exit the host [stops the child processes](child-lifeline.md).

## Status in the window

The page reads `window.api.getEngineStatus()` and listens for changes with `window.api.onEngineStatusChange`. The returned unsubscribe function stops the listener. Check `available` and `running` separately. The binary can be present while the service is restarting.

The [process tests](../src-tauri/src/engine/tests_real.rs) exercise the supervisor with a stand-in executable. Use the pair test above to check the programs that ship with Desktop.
