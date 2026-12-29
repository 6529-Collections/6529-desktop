# Desktop web bundle

The host runs [server.js](server.js) with Node.js and opens the resulting
site on the profile’s local port. The [sample server](../dev/fake-web/server.js)
implements the same startup contract for development.

## Source and output

[build-web-main.sh](build-web-main.sh) builds the website from the frontend
repository. It accepts an existing checkout through `--web-src`. It can also
prepare a checkout from `WEB_REPO` and `WEB_REF`. The default output goes
to `web-dist-main` at the repository root.

Use a clean checkout with no environment files. The script checks for
local configuration before it runs the production build.
[production-env.cjs](production-env.cjs) prepares the public build settings.
[assemble-web-main.cjs](assemble-web-main.cjs) collects the standalone server
and its dependencies. The platform packager selects the matching native
image library.

Use the website commit in [SOURCE.json](SOURCE.json) for a release.
[The source check](build-source.cjs) records the commit and the Next.js
build ID. With `--skip-build`, assembly checks both against the original
record. It replaces the previous output only after the new bundle passes
its checks. [build-web.sh](build-web.sh) uses the older renderer layout.

## Runtime

The host sets the port, loopback address and production mode for the child
process. When the host closes its input pipe, the [child exits](../docs/child-lifeline.md).
The [website guide](../docs/web-main.md) describes which revision a Desktop
user sees.

## Tests

Run these commands from the repository root with Node.js.

```sh
node --test web/production-env.test.mjs web/wallet-tables.test.mjs web/build-source.test.mjs web/build-web-main.test.mjs
node --test web/server.test.mjs
```

The first group checks build settings and wallet tables. The second group
exercises the server with test data. A failure names the case that did
not meet the server contract. Check the assembled site separately before
shipping a website change.
