// 6529 Desktop: window chrome for the page (src/window_chrome/mod.rs, docs/titlebar.md).
//
// Injected before the page's own scripts into top-level documents of the app
// origin (http://localhost:<port>) and the built-in pages. Installs, before
// first paint:
// - CSS variables on :root: --desktop-titlebar-height, --desktop-titlebar-inset-left,
//   --desktop-titlebar-inset-right, --desktop-titlebar-background;
// - attributes on <html>: data-desktop-platform, data-desktop-titlebar (overlay|native),
//   data-desktop-window (normal|maximized|fullscreen), data-desktop-focused (true|false);
// - window.__6529DesktopWindowChrome: { get(), subscribe(cb) -> unsubscribe }
//   (window.api.getWindowChrome() / onWindowChromeChange wrap it);
// - on macOS, drag and double-click for [data-desktop-drag-region];
// - a marked shim for the 6529-core fork bundle's strip (until the website
//   renders the strip from these variables itself).
// The integrated title bar ("overlay") is opt-in: an app-origin document
// asks for it with <meta name="6529-desktop-titlebar" content="1"> in its
// head; without it the window has the ordinary system title bar ("native")
// and the variables say height 0, insets 0.
(function () {
  "use strict";
  if (window.top !== window.self) return;
  var loc = window.location;
  var states = __STATES__;
  var isApp = loc.protocol === "http:" && loc.hostname === "localhost";
  var isBuiltin =
    loc.port === "" &&
    (states.native.platform === "windows"
      ? loc.protocol === "http:" && loc.hostname === "tauri.localhost"
      : loc.protocol === "tauri:" && loc.hostname === "localhost");
  if (!isApp && !isBuiltin) return;
  if (Object.prototype.hasOwnProperty.call(window, "__6529DesktopWindowChrome")) return;

  // The mode the window started in and whether
  // app-origin documents count as opted in without the meta (fork bundle).
  var initialMode = __INITIAL_MODE__;
  var forkShim = __FORK_SHIM__;
  // The strip's version text ("0.1.0", "0.1.0 local"), drawn before first
  // paint (--desktop-app-version); the host keeps it to CSS-string-safe
  // characters.
  var appVersion = __APP_VERSION__;
  // The opt-in: <meta name="6529-desktop-titlebar" content="1"> in the head.
  var OPT_IN = 'meta[name="6529-desktop-titlebar"][content="1"]';
  var state = states[initialMode];
  var listeners = [];

  function copy(s) {
    return JSON.parse(JSON.stringify(s));
  }

  // ---- CSS ----------------------------------------------------------------

  // The fork bundle (6529-core renderer) draws its strip with these inline
  // custom properties; they identify its elements without depending on the
  // build's hashed class names.
  var FORK_STRIP = 'div[style*="--core-titlebar-height"][class*="spacer"]';
  var FORK_VERSION = 'div[style*="--core-titlebar-height"][class*="version"]';

  function cssText() {
    var px = function (n) {
      return Math.max(0, Number(n) || 0) + "px";
    };
    var rules =
      ":root{" +
      "--desktop-titlebar-height:" + px(state.height) + ";" +
      "--desktop-titlebar-inset-left:" + px(state.insets.left) + ";" +
      "--desktop-titlebar-inset-right:" + px(state.insets.right) + ";" +
      "--desktop-titlebar-background:" + state.background + ";" +
      (isApp && appVersion ? "--desktop-app-version:\"" + appVersion + "\";" : "") +
      "}";
    if (isApp && state.style === "overlay") {
      // ---- SHIM for the 6529-core fork bundle (remove once the website's
      // own title strip follows docs/titlebar.md) ----
      // The strip is the caption: no text selection or I-beam on it.
      rules +=
        FORK_STRIP + "," + FORK_VERSION + "{-webkit-user-select:none;user-select:none;cursor:default}";
    }
    return rules;
  }

  var sheet = null;
  var styleEl = null;

  function applyCss() {
    var text = cssText();
    try {
      if (!sheet && typeof CSSStyleSheet === "function" && "adoptedStyleSheets" in document) {
        sheet = new CSSStyleSheet();
        document.adoptedStyleSheets = document.adoptedStyleSheets.concat([sheet]);
      }
      if (sheet) {
        sheet.replaceSync(text);
        return true;
      }
    } catch (e) {
      sheet = null;
    }
    // Older WebKit (macOS 12/13): a <style> element once <head> exists.
    var parent = document.head || document.documentElement;
    if (!parent) return false;
    if (!styleEl) {
      styleEl = document.createElement("style");
      styleEl.setAttribute("data-desktop-window-chrome", "");
      parent.appendChild(styleEl);
    }
    // Before <body> exists our own child-list observer can see this write.
    if (styleEl.textContent !== text) styleEl.textContent = text;
    return true;
  }

  function applyAttributes() {
    var root = document.documentElement;
    if (!root) return false;
    root.setAttribute("data-desktop-platform", state.platform);
    root.setAttribute("data-desktop-titlebar", state.style);
    root.setAttribute(
      "data-desktop-window",
      state.fullscreen ? "fullscreen" : state.maximized ? "maximized" : "normal"
    );
    root.setAttribute("data-desktop-focused", state.focused ? "true" : "false");
    return true;
  }

  function applyAll() {
    var cssDone = applyCss();
    var attrsDone = applyAttributes();
    return cssDone && attrsDone;
  }

  // An app-origin document decides its own mode once its head is parsed (the
  // <body> exists): overlay if it opted in (or is the fork bundle), else
  // native. It styles itself for that mode before the first paint and asks
  // the host to check; the host reads the meta from the main frame and
  // switches the window frame to match. Built-in pages follow the window's
  // current mode (the host pushes it).
  var decided = !isApp;

  function decide() {
    if (decided || !document.body) return;
    decided = true;
    var mode = forkShim || document.querySelector(OPT_IN) ? "overlay" : "native";
    if (states[mode].style !== state.style) {
      var next = copy(states[mode]);
      next.maximized = state.maximized;
      next.fullscreen = state.fullscreen;
      next.focused = state.focused;
      state = next;
    }
    var internals = window.__TAURI_INTERNALS__;
    if (internals && typeof internals.invoke === "function") {
      internals.invoke("window_chrome_page_ready", {}).catch(function () {});
    }
  }

  function settle() {
    decide();
    return applyAll() && decided;
  }

  if (!settle()) {
    // At document creation there may be no <html>, <head> or <body> yet:
    // finish as soon as the parser has inserted them (before the first paint).
    var observer = new MutationObserver(function () {
      if (settle()) observer.disconnect();
    });
    observer.observe(document, { childList: true, subtree: true });
    document.addEventListener("DOMContentLoaded", function () {
      observer.disconnect();
      settle();
    });
  }

  // A document can gain the opt-in after <body>: Next.js renders a 404 or
  // error page on the client from its error shell (<html id="__next_error__">),
  // and React then puts the layout's head (with the meta) in place and resets
  // <html>'s attributes. Until a few seconds after the load event, re-apply
  // the attributes when they are lost, and if the meta appears in a document
  // that decided native, style it for overlay and ask the host to look again.
  if (isApp && !forkShim && typeof MutationObserver === "function") {
    var lateWatch = new MutationObserver(function () {
      var root = document.documentElement;
      if (root && root.getAttribute("data-desktop-titlebar") !== state.style) applyAttributes();
      // Linux resolves both modes to native. Reapplying that same state
      // would trigger this observer again and prevent the first paint.
      if (decided && state.style !== states.overlay.style && document.querySelector(OPT_IN)) {
        var late = copy(states.overlay);
        late.maximized = state.maximized;
        late.fullscreen = state.fullscreen;
        late.focused = state.focused;
        state = late;
        applyAll();
        var internals = window.__TAURI_INTERNALS__;
        if (internals && typeof internals.invoke === "function") {
          internals.invoke("window_chrome_page_ready", {}).catch(function () {});
        }
      }
    });
    lateWatch.observe(document, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["data-desktop-titlebar"],
    });
    window.addEventListener("load", function () {
      setTimeout(function () {
        lateWatch.disconnect();
      }, 5000);
    });
  }

  // ---- State API ------------------------------------------------------------

  function update(patch) {
    if (!patch || typeof patch !== "object") return;
    var next = copy(state);
    for (var k in patch) {
      if (Object.prototype.hasOwnProperty.call(patch, k) && Object.prototype.hasOwnProperty.call(next, k)) {
        next[k] = patch[k];
      }
    }
    if (JSON.stringify(next) === JSON.stringify(state)) return;
    state = next;
    applyAll();
    listeners.slice().forEach(function (cb) {
      try {
        cb(copy(state));
      } catch (e) {
        console.error("[6529 Desktop] window chrome listener failed", e);
      }
    });
  }

  Object.defineProperty(window, "__6529DesktopWindowChrome", {
    value: Object.freeze({
      get: function () {
        return copy(state);
      },
      subscribe: function (cb) {
        if (typeof cb !== "function") return function () {};
        listeners.push(cb);
        return function () {
          var i = listeners.indexOf(cb);
          if (i !== -1) listeners.splice(i, 1);
        };
      },
      // Host -> page (window_chrome/mod.rs). Only restyles this document.
      _update: update,
    }),
    enumerable: false,
    configurable: false,
    writable: false,
  });

  // ---- Drag by script (macOS, Linux) ----------------------------------------
  // WKWebView has no -webkit-app-region. A primary-button press on a drag
  // region starts a system window drag; a double-click does what the user's
  // system setting says (on mouse up, unless the pointer moved, as macOS does).

  var CLICKABLE = { A: 1, BUTTON: 1, INPUT: 1, SELECT: 1, TEXTAREA: 1, LABEL: 1, SUMMARY: 1, VIDEO: 1, AUDIO: 1 };
  var ROLES = { button: 1, link: 1, menuitem: 1, tab: 1, checkbox: 1, radio: 1, switch: 1, option: 1, textbox: 1, slider: 1 };

  function isClickable(el) {
    if (CLICKABLE[el.tagName]) return true;
    if (el.isContentEditable) return true;
    var tabindex = el.getAttribute("tabindex");
    if (tabindex !== null && tabindex !== "-1") return true;
    return ROLES[el.getAttribute("role")] === 1;
  }

  function isDragRegion(path) {
    for (var i = 0; i < path.length; i++) {
      var el = path[i];
      if (!(el instanceof Element)) continue;
      var attr = el.getAttribute("data-desktop-drag-region");
      if (attr === "false") return false;
      if (isClickable(el)) return false;
      if (attr !== null) return true;
      if (isApp && el.matches && (el.matches(FORK_STRIP) || el.matches(FORK_VERSION))) return true;
    }
    return false;
  }

  function invoke(cmd) {
    var internals = window.__TAURI_INTERNALS__;
    if (!internals || typeof internals.invoke !== "function") return;
    internals.invoke(cmd, {}).catch(function (e) {
      console.error("[6529 Desktop] " + cmd + " failed", e);
    });
  }

  var pressX = 0;
  var pressY = 0;

  document.addEventListener(
    "mousedown",
    function (e) {
      if (state.drag !== "script" || e.button !== 0) return;
      if (!isDragRegion(e.composedPath())) return;
      e.preventDefault(); // no text selection, no focus change
      if (e.detail === 1) {
        invoke("window_chrome_start_drag");
      } else if (e.detail === 2) {
        pressX = e.screenX;
        pressY = e.screenY;
      }
    },
    true
  );

  document.addEventListener(
    "mouseup",
    function (e) {
      if (state.drag !== "script" || e.button !== 0 || e.detail !== 2) return;
      if (Math.abs(e.screenX - pressX) > 2 || Math.abs(e.screenY - pressY) > 2) return;
      if (!isDragRegion(e.composedPath())) return;
      invoke("window_chrome_title_bar_double_click");
    },
    true
  );
})();
