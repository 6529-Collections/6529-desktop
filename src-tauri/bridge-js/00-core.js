// OWNER: scaffold. Loaded first. Shared helpers for every bridge file.
//
// The build wraps all bridge-js files in one function and gives each file its
// own try block (see build_support/bridge_script.rs). So:
// - `var` declarations here are visible to later files, never global;
// - `const`/`let` in your own file stay private to your file;
// - define only your own window.* object.
//
// withGlobalTauri is false, so this goes through Tauri's internal IPC object.
// The main-window capability decides which commands actually answer.

/** Calls a Tauri command. Resolves with its result, rejects with its error. */
var invoke = function (cmd, args) {
  var internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== "function") {
    return Promise.reject(new Error("6529 Desktop bridge is not available"));
  }
  return internals.invoke(cmd, args || {});
};

/**
 * Listens to a Tauri event emitted by the host. Resolves with an unlisten
 * function. The handler receives the event payload.
 */
var listen = function (event, handler) {
  var internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.transformCallback !== "function") {
    return Promise.reject(new Error("6529 Desktop bridge is not available"));
  }
  var callback = internals.transformCallback(function (e) {
    handler(e.payload);
  });
  return invoke("plugin:event|listen", {
    event: event,
    target: { kind: "Any" },
    handler: callback,
  }).then(function (eventId) {
    return function () {
      var events = window.__TAURI_EVENT_PLUGIN_INTERNALS__;
      if (events && typeof events.unregisterListener === "function") {
        events.unregisterListener(event, eventId);
      }
      return invoke("plugin:event|unlisten", { event: event, eventId: eventId });
    };
  });
};

// The website's isElectron() checks `typeof window.api === "object"`.
// bridge-misc fills in its methods (bridge-js/20-*.js).
window.api = {};
