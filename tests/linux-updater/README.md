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

The default run uses 14 scenarios per launch mode. To include the seven
additional checks that run on pull requests, install `libglib2.0-bin` for
`gio` and run the following command.

```sh
bash tests/linux-updater/run.sh --extended
```

Each mode runs the original 14 checks first. A second pass gets a new
display, bus and network namespace and uses the same four images.

- `replaced` and `restaged` change the installed file or the downloaded
  file after Desktop offered to restart. Desktop must withdraw the offer.
- `supersession` and `promotion_then_rollback` reconstruct the files left
  after a forward exchange stops before promotion of the saved copy.
  One checks a delayed start. The other checks rollback after three crashes.
- `interrupted_rollback` fails three starts of .2, lets Desktop exchange the
  files and then stops the restored .1 twice before its page is ready.
  The failed release must hand off before account setup or the main window.
  Desktop must retain both files and withhold rollback confirmation until
  .1 passes its health check. The test then checks the upgrade to .3.
  These scenarios do not simulate a power cut.
- `launcher` opens the registered desktop entry with GIO before and after
  the upgrade. Both launches must receive the expected link.
- `resources` reports CPU, resident memory and read counts for the Desktop
  process during two ten-second samples. Reads include cached input. The
  timings include controller checks. Performance has no pass threshold.
  The update still has to complete.

Pull requests run the extraction tests and use FUSE when the runner has a
writable device. A warning about a missing device leaves FUSE untested.
Keep **Require a writable FUSE device** enabled when running the workflow
for release qualification.

These builds use the Cargo release profile, the development identity and
the sample site. They use WebKitGTK and media libraries from the test
machine. The [Linux packaging tests](../../packaging/linux/test-appimage.sh)
check the bundled libraries separately. A release still needs checks with
the website, Core, signing inputs and package built for distribution.

## Wayland on a disposable machine

Use a separate test VM without a network adapter. Start one Wayland
compositor and a session bus for a regular test user. The controller finds the Wayland
compositor and session bus in the guest. Copy the controller
into that VM. Put the four test images, digests and signed lists on a
separate virtual disk. Attach it read-only and mount it at `releases`
beside the controller. The `readonly` test checks the filesystem mount
flags. File permissions alone do not make a mount read-only.
Keep the files inside the test VM. Use a fresh folder for each run.

Run this from the folder containing the controller and the releases folder.
The test user needs Python 3.10 or later, GTK 3, WebKitGTK 4.1, desktop
utilities and FUSE for the mounted test.

```sh
work=$(mktemp -d)
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin LANG=C.UTF-8 \
  python3 -IBu drive.py fuse "$PWD/releases" --wayland
```

Use `extract` for the other launch mode. To run a subset, add scenario names
such as `signal migration` after `--wayland`. Wayland tests send SIGTERM to
the verified process. They do not test closing a window through a window
manager. The usual Linux workflow still exercises that path on X11.
