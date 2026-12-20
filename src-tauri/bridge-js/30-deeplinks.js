// OWNER: deeplinks. Deep links into the page (src/deeplink.rs).
//
// Adds to window.api, with the Electron preload's signatures (callbacks get
// `(event, payload)`, like ipcRenderer.on):
//   onNavigate(cb) / offNavigate(cb)                 host event "navigate":
//                                                    "/same-origin/path?query#fragment"
//   onWalletConnection(cb) / offWalletConnection(cb) host event "wallet-connection":
//                                                    { requestId, data }
//   navigationReady() -> Promise<void>               releases queued links
// The host holds every link until navigationReady, and again after each new
// document, so subscribe with onNavigate/onWalletConnection first.
//
// Uses bridge-misc's shared `hostChannel` (bridge-js/21-*.js) when present,
// so its placeholders and these methods share one listener list per event;
// otherwise falls back to a local equivalent.

const channel = (function () {
  if (typeof hostChannel === "function") return hostChannel;
  const channels = new Map();
  return function (name) {
    const existing = channels.get(name);
    if (existing) return existing;
    const callbacks = [];
    let registration = null;
    const created = {
      on: function (cb) {
        if (typeof cb === "function") callbacks.push(cb);
      },
      off: function (cb) {
        const index = callbacks.lastIndexOf(cb);
        if (index !== -1) callbacks.splice(index, 1);
      },
      ready: function () {
        if (!registration) {
          registration = listen(name, function (payload) {
            callbacks.slice().forEach(function (cb) {
              try {
                cb({ channel: name }, payload);
              } catch (e) {
                console.error("[6529 Desktop] a listener for " + name + " failed", e);
              }
            });
          }).catch(function (e) {
            registration = null;
            throw e;
          });
        }
        return registration;
      },
    };
    channels.set(name, created);
    return created;
  };
})();

const navigateChannel = channel("navigate");
const walletChannel = channel("wallet-connection");

const subscribe = function (target) {
  target.ready().catch(function (e) {
    console.error("[6529 Desktop] deep-link subscription failed", e);
  });
};

window.api.onNavigate = function (cb) {
  navigateChannel.on(cb);
  subscribe(navigateChannel);
};

window.api.offNavigate = function (cb) {
  navigateChannel.off(cb);
};

window.api.onWalletConnection = function (cb) {
  walletChannel.on(cb);
  subscribe(walletChannel);
};

window.api.offWalletConnection = function (cb) {
  walletChannel.off(cb);
};

// Only after both host subscriptions exist, so no released link is lost.
window.api.navigationReady = function () {
  return Promise.all([navigateChannel.ready(), walletChannel.ready()])
    .then(function () {
      return invoke("deeplink_navigation_ready");
    })
    .then(function () {
      return undefined;
    });
};
