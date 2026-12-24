# The bundled website

Desktop ships a specific build of the
[6529 frontend](https://github.com/6529-Collections/6529seize-frontend).
The installed app serves that copy locally. A website deployment changes
what a browser loads from 6529.io. Desktop gets new website code through
a new app bundle.

## From a frontend commit to a running page

[The website build](../web/build-web-main.sh) takes a frontend revision
and produces a Next.js standalone server. [The assembly script](../web/assemble-web-main.cjs)
collects the server, static files and runtime dependencies. [The entry
point](../web/server.js) starts the server with the host’s port settings.

The host starts the server before loading the app origin. A [readiness
check](../src-tauri/src/web_server/readiness.rs) waits for a response.
The webview then opens the site. The [bridge](frames.md) supplies native
features, including [browser wallet requests](wallet-forwarding.md).

[The Desktop content security policy](../web/desktop-csp.cjs) controls which
scripts run and which services the website can reach. During assembly,
Desktop records a hash of each startup script and the inline data on each
prerendered page. For pages it renders on demand, the server gives Next.js
a fresh nonce for each response.

## Prepare logs for support

Desktop limits each server or host log to 8 MiB. If the startup page reports
a port conflict, follow its port recovery steps. For other startup errors, open
**Prepare a log excerpt to share** and paste the relevant lines. Choose
**Remove common personal details**. Review the result and remove any
remaining account details or local paths. The editor works locally and leaves your
original log unchanged.

The startup page appears before the website loads. Desktop currently uses
English for the error message, instructions, log controls, status text and
native error messages in every locale. The Desktop team needs to select
translations from the system language at startup and retain English for
languages without a translation.

## Review a website change

Record the source revision and the digest of the assembled web bundle.
Open the page in a packaged Desktop build and use its controls. A page can
return HTTP 200 and display text even if its buttons never become active.
Check the home page, the browser sign-in prompt and a Wave. If a frontend
update changes how Next.js starts, review the scripts and run the
[server tests](../web/server.test.mjs) against the new bundle.

For a network operation, check
that the affected views refresh when a block completes and agree with
the replacement if the network changes that block.

[The web tests](../web/README.md) check assembly inputs and the local
server. [The parity suite](parity.md) compares rendered pages.
