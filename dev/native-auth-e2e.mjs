// End-to-end check of window.nativeAuth from the page, over the WebView2
// DevTools protocol, against the bridge-auth mock API. No real wallet,
// account or API.
//
// 1. Start the mock API (the ignored `serve_mock_api` test of the lib test binary):
//      MOCK_API_PORT=4651 <target>/debug/deps/desktop_6529-<hash> serve_mock_api --ignored --nocapture
// 2. Start the app against it, with the fake web and a debug port:
//      DESKTOP_WEB_DIR=dev/fake-web DESKTOP_API_ENDPOINT=http://127.0.0.1:4651 \
//      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333 <target>/debug/desktop-6529
// 3. node dev/native-auth-e2e.mjs --api http://127.0.0.1:4651 [--port 9333]
//
// Exits 0 when every check passes. Prints the checks, never a refresh token.
const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i === -1 ? fallback : args[i + 1];
};
const api = opt("--api", "http://127.0.0.1:4651");
const port = opt("--port", process.env.CDP_PORT || "9333");

async function evaluate(expression) {
  const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
  const target = targets.find((t) => t.type === "page" && t.url.startsWith("http://localhost:"));
  if (!target) throw new Error("no page at http://localhost:*");
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = reject;
  });
  const result = await new Promise((resolve) => {
    ws.onmessage = (event) => {
      const msg = JSON.parse(event.data);
      if (msg.id === 1) resolve(msg);
    };
    ws.send(
      JSON.stringify({
        id: 1,
        method: "Runtime.evaluate",
        params: { expression, awaitPromise: true, returnByValue: true },
      }),
    );
  });
  await new Promise((resolve) => {
    ws.onclose = resolve;
    ws.close();
  });
  if (result.error || result.result?.exceptionDetails) {
    throw new Error(JSON.stringify(result.error || result.result.exceptionDetails));
  }
  return { url: target.url, value: result.result.result.value };
}

// Run only on the sample site with a development profile.
const pageScript = `(async () => {
  if (document.documentElement.dataset.developmentProfile !== "1") {
    throw new Error("Open the sample site with a development profile.");
  }
  const API = ${JSON.stringify(api)};
  const A = "0x00000000000000000000000000000000000000Aa";
  const na = window.nativeAuth;
  const out = { keys: Object.keys(na) };
  const u = (x) => (x === undefined ? "undefined" : x);
  const err = async (p) => { try { await p; return "resolved"; } catch (e) { return { isError: e instanceof Error, message: e.message }; } };
  const next = (canned) => fetch(API + "/__mock/next", { method: "POST", body: JSON.stringify(canned) });
  const nonce = async () => (await (await fetch(API + "/api/auth/session-nonce?signer_address=" + A + "&client_type=desktop&chain_id=1")).json()).server_signature;

  out.isAvailable = await na.isAvailable();
  out.login = await na.sessionLogin({ client_type: "desktop", server_signature: await nonce(), client_signature: "0xsigned", client_address: A });
  out.refresh = await na.sessionRefresh({ client_type: "desktop", client_address: A });
  const profile = { address: A, role: null, jwt: out.refresh.access_token, profileId: "p1", profileHandle: "h1", authSessionVersion: "v2", refreshToken: null };
  const state = { version: 1, accounts: [profile], activeAddress: A };
  const empty = { version: 1, accounts: [], activeAddress: null };
  out.restored = await na.restoreProfiles(state);
  out.saved = u(await na.saveProfiles(state));
  out.restoredAgain = await na.restoreProfiles(empty);
  out.share = await na.createConnectionShare({ access_token: out.refresh.access_token, target_client_type: "desktop", client_type: "desktop", client_address: A });
  out.legacy = await err(na.createLegacyDesktopConnectionShare());
  out.redeem = await na.redeemConnectionShare({ access_token: out.refresh.access_token, connection_share_code: out.share.connection_share_code, target_client_type: "desktop" });
  await next({ status: 429, body: { error: "Too many requests" }, headers: { "Retry-After": "7" } });
  out.refresh429 = await na.sessionRefresh({ client_address: A });
  out.invalidLogin = await err(na.sessionLogin({ client_address: A }));
  out.invalidNoArgs = await err(na.sessionRefresh());
  const sig = await nonce();
  await next({ status: 201, body: { address: "0x00000000000000000000000000000000000000bb", role: null, access_token: "a", access_token_expires_at: "t", client_type: "desktop", native_refresh_token: "x", refresh_token_expires_at: "t" } });
  out.mismatch = await err(na.sessionLogin({ server_signature: sig, client_signature: "0xsigned", client_address: A }));
  out.logout = u(await na.sessionLogout({ access_token: out.redeem.access_token, client_type: "desktop", client_address: A, all_sessions: false }));
  out.remove = u(await na.removeRefreshToken({ client_type: "desktop", client_address: A }));
  out.refreshAfterLogout = await err(na.sessionRefresh({ client_address: A }));
  out.restoredAfterLogout = await na.restoreProfiles(empty);
  out.saveEmpty = u(await na.saveProfiles(empty));
  out.profilesReady = u(await na.profilesReady());
  out.restart = await err(na.restartProfileRestore());
  try { window.nativeAuth = {}; } catch (e) {}
  out.notReplaced = window.nativeAuth === na && Object.isFrozen(na);
  return JSON.stringify(out);
})()`;

const checks = [];
const check = (name, ok, detail = "") => {
  checks.push({ name, ok: Boolean(ok) });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` (${detail})` : ""}`);
};

const { url, value } = await evaluate(pageScript);
const out = JSON.parse(value);
const state = await (await fetch(`${api}/__mock/state`)).json();
const requests = await (await fetch(`${api}/__mock/requests`)).json();
console.log(`page ${url}, mock API ${api}`);

const expectedKeys = [
  "profilesReady", "restartProfileRestore", "restoreProfiles", "saveProfiles", "isAvailable",
  "removeRefreshToken", "sessionLogin", "sessionRefresh", "createConnectionShare",
  "createLegacyDesktopConnectionShare", "redeemConnectionShare", "sessionLogout",
];
check("same methods as the Electron preload", JSON.stringify(out.keys) === JSON.stringify(expectedKeys));
check("isAvailable resolves true (OS credential store)", out.isAvailable === true);
check("sessionLogin returns the session with native_refresh_token \"\"",
  out.login.native_refresh_token === "" && out.login.client_type === "desktop" &&
  out.login.address === "0x00000000000000000000000000000000000000aa" && typeof out.login.access_token === "string");
check("sessionRefresh returns a new access token, token blank",
  out.refresh.native_refresh_token === "" && out.refresh.access_token !== out.login.access_token);
const pageText = JSON.stringify(out);
const leaked = state.issued_refresh_tokens.filter((t) => pageText.includes(t));
check("no issued refresh token ever reached the page", leaked.length === 0 && state.issued_refresh_tokens.length >= 3,
  `${state.issued_refresh_tokens.length} issued`);
const refreshCalls = requests.filter((r) => r.path === "/api/auth/session-refresh");
check("refresh rotation: each refresh sent the token issued just before",
  refreshCalls.length >= 2 &&
    refreshCalls[0].body.native_refresh_token === state.issued_refresh_tokens[0] &&
    // login -> t0, refresh -> t1, redeem (same wallet, desktop) -> t2
    refreshCalls[1].body.native_refresh_token === state.issued_refresh_tokens[2]);
const native = requests.filter((r) => r.method === "POST" && r.path.startsWith("/api/auth/"));
check("native API calls carry no Origin header", native.length >= 6 && native.every((r) => !("origin" in r.headers)),
  `${native.length} calls`);
check("restoreProfiles/saveProfiles round trip",
  // The first restore returns this endpoint's saved state (empty marker after an
  // earlier run), the page's state only on a first run; after a save the saved
  // state wins over the page's.
  Array.isArray(out.restored.accounts) && out.saved === "undefined" &&
    out.restoredAgain.accounts.length === 1 &&
    out.restoredAgain.accounts[0].address === "0x00000000000000000000000000000000000000aa" &&
    out.restoredAgain.accounts[0].jwt === out.refresh.access_token &&
    out.restoredAgain.accounts[0].refreshToken === null &&
    out.restoredAgain.activeAddress === "0x00000000000000000000000000000000000000aa");
check("legacy sharing rejects locally", out.legacy.isError &&
  out.legacy.message === "Legacy connection sharing is unavailable. Use a share code." &&
  !requests.some((r) => r.path === "/api/auth/connection-share/legacy-desktop"));
check("createConnectionShare / redeem",
  out.share.target_client_type === "desktop" && typeof out.share.connection_share_code === "string" &&
  out.redeem.native_refresh_token === "" && out.redeem.client_type === "desktop");
check("sessionRefresh API failure resolves as NativeAuthFailure data",
  out.refresh429.kind === "native-auth-api-error" && out.refresh429.status === 429 &&
    out.refresh429.message === "Too many requests" && out.refresh429.retryAfter === "7" &&
    Object.keys(out.refresh429).length === 4);
check("invalid requests reject with Electron's Error message",
  out.invalidLogin.isError && out.invalidLogin.message === "Invalid native session login request" &&
  out.invalidNoArgs.message === "Invalid native session refresh request");
check("address mismatch rejected", out.mismatch.message === "Native session login response address mismatch");
check("void methods resolve undefined", out.logout === "undefined" && out.remove === "undefined" && out.saveEmpty === "undefined");
check("after logout, refresh rejects with \"Invalid session\"", out.refreshAfterLogout.message === "Invalid session");
check("after logout, the v2 profile is dropped", out.restoredAfterLogout.accounts.length === 0);
check("profilesReady resolves; restartProfileRestore refuses without a failure",
  out.profilesReady === "undefined" && out.restart.message === "No Desktop profile restore failure requires a restart");
check("window.nativeAuth cannot be replaced or patched", out.notReplaced);

const failed = checks.filter((c) => !c.ok).length;
console.log(`${checks.length - failed}/${checks.length} checks passed`);
process.exitCode = failed ? 1 : 0;
