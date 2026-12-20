// OWNER: bridge-misc. window.store: get/set/remove, persisted by the host in
// <app data dir>/store.json (src/bridge/store.rs). Same contract as Electron:
// every method returns a promise; get resolves `undefined` for a missing key.

window.store = {
  get: function (key) {
    return invoke("store_get", { key: String(key) }).then(function (result) {
      return result && result.found ? result.value : undefined;
    });
  },
  // Setting `undefined` removes the key: Electron's JSON file drops it too.
  set: function (key, value) {
    const call =
      value === undefined
        ? invoke("store_remove", { key: String(key) })
        : invoke("store_set", { key: String(key), value: value });
    return call.then(function () {
      return undefined;
    });
  },
  remove: function (key) {
    return invoke("store_remove", { key: String(key) }).then(function () {
      return undefined;
    });
  },
};
