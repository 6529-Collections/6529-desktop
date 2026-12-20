// OWNER: titlebar. window.api.getWindowChrome / onWindowChromeChange /
// offWindowChromeChange (docs/titlebar.md).
//
// The state comes from the window-chrome initialization script
// (src/window_chrome/window-chrome.js), which runs before this bridge and
// also on the built-in pages; the host pushes changes into it.

const windowChrome = function () {
  return window.__6529DesktopWindowChrome;
};
const windowChromeSubscriptions = new Map();

/** Resolves with { platform, style, height, insets: { left, right }, controls, drag, background, maximized, fullscreen, focused }. */
window.api.getWindowChrome = function () {
  const chrome = windowChrome();
  return chrome
    ? Promise.resolve(chrome.get())
    : Promise.reject(new Error("6529 Desktop window chrome is not available"));
};

/** cb(event, state), like the other window.api events. Registering the same function twice is a no-op. */
window.api.onWindowChromeChange = function (cb) {
  const chrome = windowChrome();
  if (!chrome || typeof cb !== "function" || windowChromeSubscriptions.has(cb)) return;
  windowChromeSubscriptions.set(
    cb,
    chrome.subscribe(function (state) {
      cb({ channel: "window-chrome-change" }, state);
    })
  );
};

window.api.offWindowChromeChange = function (cb) {
  const unsubscribe = windowChromeSubscriptions.get(cb);
  if (unsubscribe) {
    unsubscribe();
    windowChromeSubscriptions.delete(cb);
  }
};
