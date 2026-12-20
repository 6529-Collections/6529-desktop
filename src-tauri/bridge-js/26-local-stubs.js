// OWNER: bridge-misc. The Electron app's local features (local DB and
// indexers, IPFS node, validator, worker and log screens) are not part of
// 6529 Desktop v0. Each call answers the "nothing here" value its website
// call site handles; nothing throws synchronously. See
// src/bridge/seed_stubs.rs and the contract table in the lane notes.

const resolved = function (value) {
  return function () {
    return Promise.resolve(typeof value === "function" ? value() : value);
  };
};
const rejected = function (message) {
  return function () {
    return Promise.reject(new Error(message));
  };
};
const noop = function () {};
const unsubscribeNoop = function () {
  return function () {};
};
const emptyPage = function () {
  return { page: 1, total: 0, totalPages: 0, data: [] };
};

// window.localDb: empty local index.
window.localDb = {
  getTdhInfo: resolved(undefined),
  getTdhInfoForKey: resolved(undefined),
  getTransactions: resolved(emptyPage),
  getNfts: resolved(emptyPage),
};

// IPFS: "disabled", so media uses the remote gateway and uploads go
// through the 6529 API (IPFSContext.tsx, profilePictureUpload.ts).
const ipfsPreferences = function () {
  return { enabled: false, enabledAtStartup: false, restartRequired: false };
};
window.api.getIpfsInfo = resolved(function () {
  return { status: "disabled" };
});
window.api.getLocalIpfsPreferences = resolved(ipfsPreferences);
window.api.setLocalIpfsEnabled = resolved(ipfsPreferences);
window.api.restartForLocalIpfs = rejected("Local IPFS is not available in 6529 Desktop");
window.api.onIpfsStatusChange = unsubscribeNoop;
window.api.onLocalIpfsFrameFailed = unsubscribeNoop;

// Profile pictures: checks the size and format like Electron and normalizes
// the file name. Metadata is NOT stripped here (Electron's lossless stripper
// is not ported); the bytes go to the 6529 API exactly as the website
// uploads them.
const PFP_MAX_BYTES = 2 * 1024 * 1024;
const detectImageFormat = function (b) {
  const ascii = function (from, to) {
    return String.fromCharCode.apply(null, Array.from(b.subarray(from, to)));
  };
  if (b.length >= 8 && b[0] === 0x89 && ascii(1, 4) === "PNG" && b[4] === 0x0d) return "png";
  if (b.length >= 3 && b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff) return "jpeg";
  if (b.length >= 6 && (ascii(0, 6) === "GIF87a" || ascii(0, 6) === "GIF89a")) return "gif";
  if (b.length >= 12 && ascii(0, 4) === "RIFF" && ascii(8, 12) === "WEBP") return "webp";
  return null;
};
window.api.sanitizeProfilePicture = function (bytes) {
  if (!(bytes instanceof ArrayBuffer) || bytes.byteLength === 0) {
    return Promise.resolve({ ok: false, error: "Select a profile picture to upload." });
  }
  if (bytes.byteLength > PFP_MAX_BYTES) {
    return Promise.resolve({
      ok: false,
      error: "Profile picture is too large. The limit is 2 MB.",
    });
  }
  const format = detectImageFormat(new Uint8Array(bytes));
  if (!format) {
    return Promise.resolve({
      ok: false,
      error: "Profile picture must be a PNG, JPEG, GIF or WebP image.",
    });
  }
  return Promise.resolve({
    ok: true,
    bytes: bytes.slice(0),
    contentType: "image/" + format,
    fileName: "pfp." + (format === "jpeg" ? "jpg" : format),
  });
};

// Desktop Validator: not installed, never visible.
window.api.getDesktopValidatorVisible = resolved(false);
window.api.setDesktopValidatorVisible = resolved(false);
window.api.getDesktopValidatorStatus = resolved(function () {
  return { service: "unavailable" };
});
window.api.isDesktopValidatorInstalled = resolved(false);
window.api.openDesktopValidator = rejected("Desktop Validator launch is unavailable");

// Workers, logs, crash reports: none.
window.api.getMainWorker = resolved(function () {
  return {
    homeDir: "",
    mainTask: {
      namespace: "6529 Desktop",
      display: "6529 Desktop",
      logFile: "",
      cronExpression: null,
    },
  };
});
window.api.getScheduledWorkers = resolved(function () {
  return { homeDir: "", rpcProviders: [], tasks: [] };
});
window.api.getCrashReports = resolved(function () {
  return [];
});
window.api.onWorkerUpdate = noop;
window.api.offWorkerUpdate = noop;
window.api.getLastLines = resolved(function () {
  return { lines: [] };
});
window.api.getPreviousLines = resolved(function () {
  return { lines: [] };
});
window.api.startTail = noop;
window.api.stopTail = noop;
window.api.onTailLine = noop;
window.api.showFile = noop;
window.api.openLogs = noop;
window.api.extractCrashReport = noop;

// Never sent by Electron's main process either.
window.api.handleWalletResponse = noop;
