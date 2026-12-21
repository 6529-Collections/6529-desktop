# Test Linux AppImage updates

Use a clean checkout with the RC10 history. Run the test as a regular user on
a disposable x86_64 Linux machine. The [workflow](../../.github/workflows/updater-linux.yml)
lists the packages and pins Rust and OpenSSL. The test needs user namespaces
and a writable FUSE device. It downloads the pinned AppImage runtime, Node
and the dependencies in the two Cargo lockfiles.

```sh
bash tests/linux-updater/run.sh
```

The test builds four AppImages in a temporary folder. It labels the RC10
host `.0` and builds `.1`, `.2` and `.3` from the current commit. The first
step replaces `.0` by hand. Desktop then finds and installs two successive
updates. The test checks the running version, the executable and AppImage
digests, the link handler and a value the sample site wrote to the profile.

The controller serves a local release list with both test signatures. Each
launch mode gets its own display, session bus and network with loopback only.
Each scenario gets a fresh home folder. A failed check stops the run and
prints the last bridge events and host messages.

Pull requests run the extraction tests and use FUSE when the runner has a
writable device. A warning about a missing device leaves FUSE untested.
Keep **Require a writable FUSE device** enabled when running the workflow
for release qualification.

These builds use the Cargo release profile, the development identity and
the sample site. They use WebKitGTK and media libraries from the test
machine. The [Linux packaging tests](../../packaging/linux/test-appimage.sh)
check the bundled libraries separately. A release still needs checks with
the website, Core, signing inputs and package built for distribution.
