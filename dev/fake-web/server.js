// Dev stand-in for the web bundle's server.js: DESKTOP_WEB_DIR=dev/fake-web.
// The host probes both loopbacks unless IPv6 is unavailable.
const http = require("node:http");
const fs = require("node:fs");
const path = require("node:path");
const port = Number(process.env.PORT || 6529);
const host = "127.0.0.1";

// Lifeline (docs/child-lifeline.md): the host gives this process a stdin pipe
// and DESKTOP_STDIN_LIFELINE=1. The host never writes to it, so EOF means the
// host is gone (quit, crash or SIGKILL): exit at once. Without the variable
// (run by hand, stdin a terminal or /dev/null) nothing changes.
if (process.env.DESKTOP_STDIN_LIFELINE === "1") {
  const exitNow = () => process.exit(0);
  process.stdin.on("end", exitNow);
  process.stdin.on("close", exitNow);
  process.stdin.on("error", exitNow);
  process.stdin.resume();
}

const objects = ["api", "nativeAuth", "store", "notifications", "updater", "seedConnector"];
const developmentProfile = process.env.DESKTOP_DEVELOPMENT_PROFILE === "1" ? "1" : "0";
const page = `<!doctype html><html lang="en" data-development-profile="${developmentProfile}"><head><meta charset="utf-8"><title>Fake web</title>
<style>body{background:#131316;color:#e6e6ea;font:15px system-ui;padding:2rem}a{color:#7cf}button{margin:.2rem}pre{background:#1d1d22;padding:.75rem}</style></head>
<body><h1>6529 Desktop fake web</h1>
<p>origin: <b id="origin"></b></p><p>typeof window.api: <b id="api"></b></p>
<p>${objects.map((o) => `<button data-o="${o}">window.${o}</button>`).join("")}
<button id="ping">invoke desktop_ping</button></p>
<p><a id="ext" href="https://6529.io/">https://6529.io/ (external)</a> |
<a id="blank" href="https://github.com/6529-Collections" target="_blank">target=_blank (external)</a> |
<a id="same" href="/second">/second (same origin)</a> |
<a id="blank-same" href="/second?from=blank" target="_blank">target=_blank (same origin)</a> |
<a id="selftest" href="/bridge-selftest.html">bridge self-test</a> |
<a id="frames" href="/frames.html">frames self-test</a> |
<a id="links" href="/links.html">links self-test</a></p>
<pre id="out"></pre>
<script>
const out = (v) => (document.getElementById("out").textContent = typeof v === "string" ? v : JSON.stringify(v, null, 2));
document.getElementById("origin").textContent = location.origin + location.pathname;
document.getElementById("api").textContent = typeof window.api;
document.querySelectorAll("button[data-o]").forEach((b) => (b.onclick = () => {
  const o = window[b.dataset.o];
  out(o === undefined ? "window." + b.dataset.o + " is undefined" : { [b.dataset.o]: Object.keys(o).map((k) => k + ": " + typeof o[k]) });
}));
document.getElementById("ping").onclick = () => window.__TAURI_INTERNALS__.invoke("desktop_ping").then(out, (e) => out("error: " + e));
</script></body></html>`;
const sendFile = (res, name, replace) => {
  let body = fs.readFileSync(path.join(__dirname, name), "utf8");
  if (replace) body = replace(body);
  res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(body);
};

const MEDIA_TYPES = { mp4: "video/mp4", webm: "video/webm", m4a: "audio/mp4" };
const sendMedia = (req, res, name, ext) => {
  const file = path.join(__dirname, "media", name);
  let size;
  try {
    size = fs.statSync(file).size;
  } catch {
    return res.writeHead(404).end();
  }
  const headers = { "content-type": MEDIA_TYPES[ext], "accept-ranges": "bytes" };
  const range = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range || "");
  if (!range || (range[1] === "" && range[2] === "")) {
    res.writeHead(200, { ...headers, "content-length": size });
    return fs.createReadStream(file).pipe(res);
  }
  const start = range[1] === "" ? Math.max(0, size - Number(range[2])) : Number(range[1]);
  const end = range[1] === "" || range[2] === "" ? size - 1 : Math.min(Number(range[2]), size - 1);
  if (start > end || start >= size) {
    return res.writeHead(416, { "content-range": `bytes */${size}` }).end();
  }
  res.writeHead(206, { ...headers, "content-length": end - start + 1, "content-range": `bytes ${start}-${end}/${size}` });
  fs.createReadStream(file, { start, end }).pipe(res);
};

// A second server on another port, in this same process (so it lives and
// dies with it): the cross-origin frames of /frames.html.
const other = http
  .createServer((req, res) => {
    if (req.url.split("?")[0] === "/frame-probe.html") return sendFile(res, "frame-probe.html");
    res.writeHead(404).end();
  })
  .listen(0, host, () => console.log(`fake web: cross-origin frame server on port ${other.address().port}`));

function start() {
  const handle = (req, res) => {
    if (req.url === "/favicon.ico") return res.writeHead(204).end();
    const route = req.url.split("?")[0];
    // Frames self-test (frames-and-signals lane): iframes, external links, no bridge in frames.
    if (route === "/frames.html") {
      return sendFile(res, "frames.html", (b) => b.replace("__OTHER_PORT__", String(other.address().port)));
    }
    if (route === "/frame-probe.html" || route === "/frame-nav.html") return sendFile(res, route.slice(1));
    // target=_blank links self-test (fixes lane).
    if (route === "/links.html") return sendFile(res, "links.html");
    // Title-bar opt-in self-test (titlebar lane).
    if (route === "/titlebar.html") return sendFile(res, "titlebar.html");
    if (route === "/deeplink-probe.html") return sendFile(res, "deeplink-probe.html");
    // Media and calls self-test (Linux): decoders, playback, supportsCalls.
    if (route === "/media.html") return sendFile(res, "media.html");
    // Sample media for it (packaging/linux/test-appimage.sh writes them into
    // media/ of the bundled copy), with Range support as a media server has.
    const sample = /^\/media\/(sample\.(mp4|webm|m4a))$/.exec(route);
    if (sample) return sendMedia(req, res, sample[1], sample[2]);
    // A page tells the test it is ready for a real click (links.html?real=1);
    // the line lands in the host's web-server.log.
    if (route === "/__selftest-ready") {
      console.log(`fake web: selftest ready: ${new URL(req.url, "http://x").searchParams.get("page")}`);
      return res.writeHead(204).end();
    }
    // Bridge self-test (bridge-misc lane): calls every bridge method, prints PASS/FAIL.
    if (route === "/bridge-selftest.html") {
      res.setHeader("Cache-Control", "no-store");
      return sendFile(res, "bridge-selftest.html", (html) => html.replace("__DEVELOPMENT_PROFILE__", developmentProfile));
    }
    res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" }).end(page);
  };
  const primary = http.createServer(handle);
  const failed = (error) => {
    if (primary.listening) primary.close();
    console.error(`ERROR ${error.code || "UNKNOWN"} ${error.message}`);
    process.exit(2);
  };
  primary.on("error", failed);
  primary.listen(port, host, () => {
    const bound = primary.address().port;
    const second = http.createServer(handle);
    const bindError = (error) => {
      // Same narrow exception as the packaged server, only on the ::1 bind.
      const code = error.code ?? error.errno;
      if ([
        "EADDRNOTAVAIL", "EAFNOSUPPORT", "EPROTONOSUPPORT",
        "WSAEADDRNOTAVAIL", "WSAEAFNOSUPPORT", "WSAEPROTONOSUPPORT",
        10049, 10047, 10043,
      ].includes(code)) {
        console.log(`READY4 http://localhost:${bound}`);
      } else {
        failed(error);
      }
    };
    second.once("error", bindError);
    try {
      second.listen({ port: bound, host: "::1", exclusive: true }, () => {
        second.off("error", bindError);
        second.on("error", failed);
        console.log(`fake web listening on http://${host}:${bound}`);
      });
    } catch (error) {
      bindError(error);
    }
  });
}
start();
