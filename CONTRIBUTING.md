# Contributing to 6529 Desktop

6529 Desktop uses a Rust host to run the 6529 website on Windows, macOS and Linux.
Changes to the website itself belong in the
[frontend repository](https://github.com/6529-Collections/6529seize-frontend).

## Report a problem

Search existing issues before opening one. Include your operating system, Desktop
version, steps to reproduce the problem, expected result and actual result.
Remove account data, local paths and private messages from screenshots and logs.
[Report security issues privately](SECURITY.md).

## Test a change

Install the [build prerequisites](docs/dev.md) and Node.js. From the repository root,
run the JavaScript tests and the Rust checks.

```sh
node --test tests/bridge/*.test.mjs
node --test web/production-env.test.mjs web/wallet-tables.test.mjs
node --test web/server.test.mjs
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

A failing test prints its name. Run it again after fixing the cause. For a change
to the bridge, test which documents can call the command and which calls the
host refuses. For a change to updates, test the feature sets in
[the checks workflow](.github/workflows/checks.yml).

## Write and submit the change

1. Start a branch from the current `main`. Keep the change focused on one problem.
2. Add a regression test for a bug fix. Update the relevant documentation and run
   [6529 Writer](https://github.com/6529-Collections/6529-writer) as described in
   [AGENTS.md](AGENTS.md).
3. Check your Git name and email. Sign off your own commits with `git commit -s`
   to certify the [Developer Certificate of Origin](https://developercertificate.org/).
4. Open a pull request into `main`. Include the checks you ran, the systems you
   tested and any checks you skipped. Describe what someone using the app
   would see if the change failed.

A member of the 6529 maintainers team reviews the change and can merge it
after the required checks pass and review threads are resolved. A maintainer
can merge their own pull request. GitHub records that decision at merge.
