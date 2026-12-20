// OWNER: bridge-misc. Seed wallets are not part of 6529 Desktop v0
// (src/bridge/seed_stubs.rs). This answers Electron's generic channels
// (send / sendSync / invoke / on), the seed-wallet listeners,
// window.seedConnector and window.walletPasswords with "not available" in
// the shapes the website tolerates. Nothing here talks to the host, so no
// key, mnemonic or password can reach the page.

const SEED_NOT_AVAILABLE = "Seed wallets are not available in 6529 Desktop";
const LOCAL_NOT_AVAILABLE = "Local blockchain workers are not available in 6529 Desktop";

// Electron's GENERIC_IPC_CHANNELS (electron-src/preload.ts).
const SEED_CHANNELS = new Set([
  "addSeedWallet",
  "importSeedWallet",
  "deleteSeedWallet",
  "getSeedWallets",
  "getSeedWallet",
]);
const LOCAL_CHANNELS = new Set([
  "addRpcProvider",
  "setRpcProviderActive",
  "deactivateRpcProvider",
  "deleteRpcProvider",
  "manualStartWorker",
  "fullRefreshWorker",
  "resetTransactionsToBlock",
  "recalculateTransactionsOwners",
  "reconcileTransactions",
  "resetWorker",
  "stopWorker",
]);

const allowedChannel = function (channel) {
  if (!SEED_CHANNELS.has(channel) && !LOCAL_CHANNELS.has(channel)) {
    // Same as Electron: other channels are not reachable from the page.
    throw new Error('IPC channel "' + channel + '" is not available to the page');
  }
  return channel;
};

const notAvailableMessage = function (channel) {
  return SEED_CHANNELS.has(channel) ? SEED_NOT_AVAILABLE : LOCAL_NOT_AVAILABLE;
};

// Synchronous, like ipcRenderer.sendSync. A fresh object each call.
window.api.sendSync = function (channel) {
  allowedChannel(channel);
  if (channel === "getSeedWallets") return { error: false, data: [] };
  return { error: true, data: notAvailableMessage(channel) };
};
window.api.send = function (channel) {
  allowedChannel(channel);
};
window.api.invoke = function (channel) {
  allowedChannel(channel);
  return Promise.reject(new Error(notAvailableMessage(channel)));
};
window.api.on = function (channel) {
  allowedChannel(channel);
};

const seedWalletsChange = hostChannel("seed-wallets-change", true);
window.api.onSeedWalletsChange = function (cb) {
  seedWalletsChange.on(cb);
};
window.api.offSeedWalletsChange = function (cb) {
  seedWalletsChange.off(cb);
};

// Subscriptions take a callback(value) and return an unsubscribe function.
const seedSubscription = function (name) {
  const channel = hostChannel(name, true);
  return function (callback) {
    if (typeof callback !== "function") return function () {};
    const listener = function (_event, value) {
      callback(value);
    };
    channel.on(listener);
    return function () {
      channel.off(listener);
    };
  };
};

const toasts = hostChannel("seed-connector-show-toast", true);
const disconnects = hostChannel("seed-connector-disconnect", true);

window.seedConnector = {
  initRequest: function () {
    return Promise.reject(new Error(SEED_NOT_AVAILABLE));
  },
  onInitRequest: seedSubscription("seed-connector-init-request"),
  onSettled: seedSubscription("seed-connector-settled"),
  onWalletInvalidated: seedSubscription("seed-wallet-lock-changed"),
  // Electron echoes toasts back to the page; so does this.
  showToast: function (toast) {
    toasts.emit(toast);
  },
  onShowToast: seedSubscription("seed-connector-show-toast"),
  confirm: function () {},
  reject: function () {},
  // Nothing is connected; forget any stored seed-wallet connection, as
  // Electron does, and tell the page.
  disconnect: function () {
    return window.store
      .remove("seize-app-connection-seed-wallet")
      .catch(function () {})
      .then(function () {
        disconnects.emit(undefined);
      });
  },
  onDisconnect: seedSubscription("seed-connector-disconnect"),
};

const passwordsUnavailable = function () {
  return Promise.resolve({ ok: false, code: "unavailable" });
};

window.walletPasswords = {
  isAvailable: function () {
    return Promise.resolve(false);
  },
  generate: passwordsUnavailable,
  hasSavedPassword: function () {
    return Promise.resolve(false);
  },
  unlock: passwordsUnavailable,
  lock: function () {
    return Promise.resolve();
  },
  recover: passwordsUnavailable,
  offerSave: passwordsUnavailable,
  forget: passwordsUnavailable,
};
