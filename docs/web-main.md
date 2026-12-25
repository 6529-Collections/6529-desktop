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
prerendered page. The API documentation uses a separate website build. Desktop
checks its startup scripts separately. Links to the exported HTML files open
the corresponding documentation pages. For pages it renders on demand, the
server gives Next.js a fresh nonce for each response.

## Public peer chat

The bundled website checks membership at `https://wave-peer.6529.io/v1/view`
and exchanges messages through `wss://wave-peer.6529.io/v1/relay`. Desktop
lists both paths in `connect-src`. When the website changes either address,
check the [connection policy](../web/desktop-csp.cjs) before packaging Desktop.

The [server tests](../web/server.test.mjs) check both paths in the headers
for a sample Wave page. They also check that a page can still deny connections.
They use a sample site and send no peer messages.

## Upload media

The website asks the API for a signed URL before it uploads a file or one
part of a file. The signature covers the upload method and object. The
browser also checks the destination against the app’s connection policy.

To build a website bundle with uploads, pass `--upload-origins FILE` to
`web/build-web-main.sh`. Supply a JSON object with four regional S3 origins
under `media`, `ingest`, `attachments` and `artwork`. Each value is an HTTPS
origin without a path, query or trailing slash. The assembler adds the
allowed paths for that service. It stores them in the website bundle.
Use only public origins. Without this file, the build omits these destinations.

## Prepare logs for support

Desktop limits each server or host log to 8 MiB. If the startup page reports
a port conflict, follow its port recovery steps. For other startup errors, open
**Prepare a log excerpt to share** and paste the relevant lines. Choose
**Remove common personal details**. Review the result and remove any
remaining account details or local paths. The editor works locally and leaves your
original log unchanged.

## Language support

Changing the website language leaves some Desktop messages in English.

- The startup page appears before the website loads. The recovery steps,
  log controls and native errors tell you how to reopen the app.
- When you open too many links at once, the notice tells you when to try
  again. Desktop marks this text as English for screen readers.
- The sign-in prompt names the account and the type of device you chose
  and asks you to confirm. The update prompt lists the settings you chose
  and explains how they affect automatic installs.

Windows uses the system language for its dialog buttons. On macOS and Linux
the buttons read **Cancel** and **Continue**. Until these messages have
translations, choose **Cancel** if you are unsure what the prompt means.

The Desktop team owns translation of these messages. Use the system
language at startup and the website language for requests made after
startup. Keep English as the fallback when a translation is missing.
The website and app need to agree on message codes before the website can
translate the results of these requests.

## Review a website change

Record the source revision and the digest of the assembled web bundle.
Open the page in a packaged Desktop build and use its controls. A page can
return HTTP 200 and display text even if its buttons never become active.
Check the home page, the browser sign-in prompt and a Wave. Open Search in
the API documentation and select a result. If a frontend update changes
how Next.js starts, review the scripts and run the
[server tests](../web/server.test.mjs) against the new bundle.

For a network operation, check
that the affected views refresh when a block completes and agree with
the replacement if the network changes that block.

[The web tests](../web/README.md) check assembly inputs and the local
server. [The parity suite](parity.md) compares rendered pages.
