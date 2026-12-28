// OWNER: bridge-misc. Shared host-event plumbing for window.api, plus
// getInfo and openExternal / openExternalChrome / Firefox / Brave.

/**
 * Electron-style listener lists on top of Tauri events. Shared on purpose
 * (`var`) with every later bridge file: the deeplinks lane uses it for
 * `navigate` and `wallet-connection`.
 *
 * hostChannel(name, localOnly) returns one object per name:
 *   on(cb)        add cb; it is called as cb(event, payload), like
 *                 ipcRenderer.on, for every host event `name`
 *                 (Rust: `app.emit(name, payload)`)
 *   off(cb)       remove cb
 *   emit(payload) call the listeners from the page (stubs, local echoes)
 *   ready()       resolves once the host listener is registered, rejects if
 *                 it could not be (the next call retries); await it before
 *                 asking the host to send queued events
 *   count()       number of listeners
 * localOnly: never subscribe to the host (page-only events).
 */
var hostChannel = (function () {
  const channels = new Map();
  return function (name, localOnly) {
    const existing = channels.get(name);
    if (existing) return existing;
    const callbacks = new Set();
    let registration = null;
    const emit = function (payload) {
      Array.from(callbacks).forEach(function (cb) {
        try {
          cb({ channel: name }, payload);
        } catch (e) {
          console.error("[6529 Desktop] a listener for " + name + " failed", e);
        }
      });
    };
    // Rejects when the host listener could not be registered, so callers that
    // gate on it (navigationReady, the updater) never ask the host to release
    // events nobody receives. The next call tries again.
    const ready = function () {
      if (localOnly) return Promise.resolve();
      if (!registration) {
        registration = listen(name, emit).then(
          function () {
            return undefined;
          },
          function (e) {
            registration = null;
            console.error("[6529 Desktop] could not listen to " + name, e);
            throw e instanceof Error ? e : new Error(String(e));
          }
        );
      }
      return registration;
    };
    const channel = {
      on: function (cb) {
        if (typeof cb !== "function") return;
        callbacks.add(cb);
        // Logged in ready(); a later ready() (navigationReady) retries.
        ready().catch(function () {});
      },
      off: function (cb) {
        callbacks.delete(cb);
      },
      emit: emit,
      ready: ready,
      count: function () {
        return callbacks.size;
      },
    };
    channels.set(name, channel);
    return channel;
  };
})();

window.api.getInfo = function () {
  return invoke("app_get_info");
};

// The website does not wait for an answer to these calls. Keep the notice
// local to this window, without interrupting the user or displaying the URL.
let linkNotice;
const showLinkLimit = function () {
  if (linkNotice || !document.body) return;
  const notice = document.createElement("div");
  notice.setAttribute("role", "status");
  const locale = desktopLocale(document.documentElement?.lang);
  const translated = typeof linkLimitText !== "undefined" &&
    Object.prototype.hasOwnProperty.call(linkLimitText, locale) && linkLimitText[locale];
  notice.setAttribute("lang", translated ? locale : "en");
  notice.setAttribute("dir", translated ? translated.dir : "ltr");
  linkNotice = notice;
  document.body.appendChild(notice);
  // Let the empty live region enter the accessibility tree before filling it.
  window.setTimeout(function () {
    notice.style.cssText =
      "position:fixed;bottom:24px;left:50%;transform:translateX(-50%);" +
      "max-width:calc(100vw - 32px);width:max-content;box-sizing:border-box;" +
      "background:Canvas;color:CanvasText;border:1px solid currentColor;" +
      "padding:12px 16px;border-radius:8px;font:16px/1.4 system-ui;" +
      "pointer-events:none;z-index:2147483647";
    notice.textContent = translated?.text || "Too many links at once. Wait five seconds and try again.";
    window.setTimeout(function () {
      notice.textContent = "";
      notice.remove();
      linkNotice = undefined;
    }, 5000);
  }, 50);
};

const openExternal = function (url, browser) {
  if (typeof url !== "string" && !(url instanceof URL)) {
    console.warn("[6529 Desktop] openExternal needs a URL string");
    return;
  }
  invoke("app_open_external", { url: String(url), browser: browser || null }).catch(
    function (e) {
      if (e === "external-open-limit") {
        showLinkLimit();
        return;
      }
      console.warn("[6529 Desktop] could not open the link:", e);
    }
  );
};

// Electron sends these without waiting for an answer: return nothing.
window.api.openExternal = function (url) {
  openExternal(url, null);
};
window.api.openExternalChrome = function (url) {
  openExternal(url, "chrome");
};
window.api.openExternalFirefox = function (url) {
  openExternal(url, "firefox");
};
window.api.openExternalBrave = function (url) {
  openExternal(url, "brave");
};
