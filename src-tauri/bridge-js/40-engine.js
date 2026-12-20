// OWNER: engine. 6529 Core status for the page. The page never gets the
// engine's token or port: the host alone talks to the engine.

/**
 * Resolves with `{ available, version, apiVersion, running, restarts, error }`:
 * - available:  the bundled 6529 Core engine is present and has its serve mode
 * - version:    the version it reports (e.g. "0.1.0+g4d2198cd53d0"), or null
 * - apiVersion: its API version once it has answered, or null
 * - running:    it is up and answering health checks
 * - restarts:   how many times the app has restarted it
 * - error:      why it is unavailable or not running, or null
 * Waits for the first status while the engine is starting.
 */
window.api.getEngineStatus = function () {
  return invoke("engine_status");
};

/**
 * Calls `callback(status)` (same shape as above) whenever the engine's status
 * changes. Returns a function that removes the listener.
 */
window.api.onEngineStatusChange = function (callback) {
  if (typeof callback !== "function") return function () {};
  const channel = hostChannel("engine-status");
  const listener = function (_event, status) {
    callback(status);
  };
  channel.on(listener);
  return function () {
    channel.off(listener);
  };
};
