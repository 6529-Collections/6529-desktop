// OWNER: bridge-auth
//
// window.nativeAuth: the Electron preload's `nativeAuth` object
// (6529-core electron-src/preload.ts) on top of the bridge-auth commands
// (src-tauri/src/bridge/auth.rs). Legacy sharing rejects locally.
// For the remaining methods:
// - void methods resolve with `undefined`;
// - failures reject with an `Error` carrying the host's message;
// - sessionRefresh resolves API failures as
//   `{ kind: "native-auth-api-error", status, message, retryAfter? }`, which
//   the website unwraps with `unwrapNativeAuthResult`.
// Refresh tokens never cross this bridge: session responses carry
// `native_refresh_token: ""`.

const toError = function (error) {
  if (error instanceof Error) return error;
  if (typeof error === "string") return new Error(error);
  if (error && typeof error.message === "string") return new Error(error.message);
  return new Error("Native auth request failed");
};

const call = function (cmd, args) {
  return invoke(cmd, args).catch(function (error) {
    throw toError(error);
  });
};

const callVoid = function (cmd, args) {
  return call(cmd, args).then(function () {
    return undefined;
  });
};

// Tauri runs profile commands on a worker pool. Keep the order of page calls.
let profileTail = Promise.resolve();
const profileChange = async function (cmd, state) {
  const args = { state: JSON.parse(JSON.stringify(state ?? null)) };
  const next = profileTail.then(function () { return call(cmd, args); });
  profileTail = next.then(function () {
    if (typeof recoverWalletResult === "function") recoverWalletResult();
  }, function () {});
  return next;
};

const nativeAuth = Object.freeze({
  profilesReady: function () {
    return callVoid("native_auth_profiles_ready");
  },
  restartProfileRestore: function () {
    return callVoid("native_auth_restart_profile_restore");
  },
  restoreProfiles: function (current) {
    return profileChange("native_auth_restore_profiles", current);
  },
  saveProfiles: function (state) {
    return profileChange("native_auth_save_profiles", state).then(function () {});
  },
  isAvailable: function () {
    return call("native_auth_is_available");
  },
  removeRefreshToken: function (request) {
    return callVoid("native_auth_remove_refresh_token", { request: request });
  },
  sessionLogin: function (request) {
    return call("native_auth_session_login", { request: request });
  },
  sessionRefresh: function (request) {
    return call("native_auth_session_refresh", { request: request });
  },
  createConnectionShare: function (request) {
    return call("native_auth_connection_share", {
      request: request,
      locale: desktopLocale(window.document?.documentElement?.lang),
    });
  },
  // Keep the method name for compatibility with the Electron bridge.
  createLegacyDesktopConnectionShare: function () {
    return Promise.reject(new Error("Legacy connection sharing is unavailable. Use a share code."));
  },
  redeemConnectionShare: function (request) {
    return call("native_auth_redeem_connection_share", { request: request });
  },
  sessionLogout: function (request) {
    return callVoid("native_auth_session_logout", { request: request });
  },
});

// Like contextBridge.exposeInMainWorld: the page cannot replace or patch it.
Object.defineProperty(window, "nativeAuth", {
  value: nativeAuth,
  enumerable: true,
  writable: false,
  configurable: false,
});
