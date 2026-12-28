// OWNER: bridge-misc (automatic updates: auto-update lane).
// window.updater with Electron's methods and events (src/bridge/updater.rs),
// plus the state in the release standard's words:
// - checkUpdates(): a check; answers update-available / update-not-available
//   / update-error, and update-state.
// - downloadUpdate(): "Update now"; update-progress {percent, transferred,
//   total}, then update-downloaded {version} or update-error {message, kind}.
//   Returns the IPC promise, rejected with the reason when refused.
// - installUpdate(): "Restart to update"; returns the IPC promise, rejected
//   (and update-error sent) when it can't install now.
// - getState(): the state {id: "U1".."U15", state, label, headline, ...};
//   null in builds that do not install their own updates.
// - setSettings({check, auto}): "Check for new releases" and "Install
//   updates automatically"; resolves to the new state.
// - setBusy(busy, reason): the page has work in flight (an upload, an
//   unsent drop); while busy, installUpdate() rejects with the reason.
// - onUpdateState/offUpdateState: the state whenever it changes.
// Never throws.

const UPDATE_EVENTS = [
  "update-available",
  "update-not-available",
  "update-error",
  "update-progress",
  "update-downloaded",
  "update-state",
];

const warnUpdater = function (e) {
  console.warn("[6529 Desktop] updater:", e);
};

// Host events must be subscribed before the host answers, or the answer is lost.
const updaterReady = function () {
  return Promise.all(
    UPDATE_EVENTS.map(function (name) {
      return hostChannel(name).ready();
    })
  );
};

const updaterListeners = function (name) {
  const channel = hostChannel(name);
  return [
    function (cb) {
      channel.on(cb);
    },
    function (cb) {
      channel.off(cb);
    },
  ];
};

const available = updaterListeners("update-available");
const notAvailable = updaterListeners("update-not-available");
const updateError = updaterListeners("update-error");
const progress = updaterListeners("update-progress");
const downloaded = updaterListeners("update-downloaded");
const updateState = updaterListeners("update-state");

window.updater = {
  checkUpdates: function () {
    updaterReady()
      .then(function () {
        return invoke("updater_check");
      })
      .catch(warnUpdater);
  },
  onUpdateAvailable: available[0],
  offUpdateAvailable: available[1],
  onUpdateNotAvailable: notAvailable[0],
  offUpdateNotAvailable: notAvailable[1],
  onUpdateError: updateError[0],
  offUpdateError: updateError[1],
  onUpdateProgress: progress[0],
  offUpdateProgress: progress[1],
  onUpdateDownloaded: downloaded[0],
  offUpdateDownloaded: downloaded[1],
  onUpdateState: updateState[0],
  offUpdateState: updateState[1],
  downloadUpdate: function () {
    // A refusal ("Please wait a moment and try again.", "The last download
    // failed. Try again after ...") rejects with its reason.
    return updaterReady().then(function () {
      return invoke("updater_download");
    });
  },
  installUpdate: function () {
    return updaterReady().then(function () {
      return invoke("updater_install");
    });
  },
  getState: function () {
    return invoke("updater_state").catch(function (e) {
      warnUpdater(e);
      return null;
    });
  },
  setBusy: function (busy, reason) {
    return invoke("updater_set_busy", {
      busy: busy === true,
      reason: typeof reason === "string" ? reason : null,
    });
  },
  setSettings: function (settings) {
    const s = settings && typeof settings === "object" ? settings : {};
    return invoke("updater_set_settings", {
      locale: desktopLocale(window.document?.documentElement?.lang),
      check: typeof s.check === "boolean" ? s.check : null,
      auto: typeof s.auto === "boolean" ? s.auto : null,
    });
  },
};
