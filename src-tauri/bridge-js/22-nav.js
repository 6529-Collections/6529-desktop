// OWNER: bridge-misc (WKWebView history tracking: titlebar). window.api navigation for the title bar (goBack,
// goForward, getNavigationState, on/offNavigationStateChange) and
// on/offOpenSearch (Ctrl/Cmd+F). Runs in the page; see src/bridge/nav.rs.
// Also installs placeholders for the deeplinks lane's methods.

const nav = window.navigation;
const hasNavigationApi =
  !!nav && typeof nav.back === "function" && typeof nav.forward === "function" &&
  typeof nav.canGoBack === "boolean" && typeof nav.canGoForward === "boolean";

// Without the Navigation API (WKWebView before Safari 26: macOS 12-15), the
// page cannot ask whether it can go forward, and history.length does not drop
// when going back. So each same-origin history entry carries its position in
// history.state (`__6529NavIndex`, merged into whatever state the page keeps,
// e.g. Next.js's router state), and sessionStorage remembers the current and
// the furthest position for full document loads (titlebar lane).
const NAV_INDEX = "__6529NavIndex";
const NAV_SESSION = "6529-desktop-nav";
const navTrack = { current: 0, max: 0 };

const navStateIndex = function (state) {
  return state && typeof state === "object" && typeof state[NAV_INDEX] === "number"
    ? state[NAV_INDEX]
    : null;
};
const withNavIndex = function (state, index) {
  if (state === null || state === undefined) {
    const fresh = {};
    fresh[NAV_INDEX] = index;
    return fresh;
  }
  // A non-object state cannot carry the index: keep the page's value.
  if (typeof state !== "object" || Array.isArray(state)) return state;
  const out = Object.assign({}, state);
  out[NAV_INDEX] = index;
  return out;
};
let navStorageDirty = false;
const saveNavTrack = function () {
  try {
    window.sessionStorage.setItem(NAV_SESSION, JSON.stringify(navTrack));
    navStorageDirty = false;
  } catch (e) {
    // An older value may still be readable.
    navStorageDirty = true;
  }
};
const loadNavTrack = function () {
  try {
    const saved = JSON.parse(window.sessionStorage.getItem(NAV_SESSION) || "null");
    if (saved && typeof saved.current === "number" && typeof saved.max === "number") return saved;
  } catch (e) {
    // ignore
  }
  return null;
};

const navState = function () {
  if (hasNavigationApi) {
    return { canGoBack: nav.canGoBack, canGoForward: nav.canGoForward };
  }
  return { canGoBack: navTrack.current > 0, canGoForward: navTrack.current < navTrack.max };
};

const navChannel = hostChannel("nav-state-change", true);
let navNotifyQueued = false;
const notifyNavState = function () {
  if (navNotifyQueued) return;
  navNotifyQueued = true;
  setTimeout(function () {
    navNotifyQueued = false;
    navChannel.emit(navState());
  }, 0);
};

if (hasNavigationApi) {
  nav.addEventListener("currententrychange", notifyNavState);
  nav.addEventListener("navigatesuccess", notifyNavState);
} else {
  const originalPush = window.history.pushState;
  const originalReplace = window.history.replaceState;
  // This document's entry: a known one (reload, back/forward to a document)
  // keeps its position; a new one follows the last position and drops the
  // entries after it.
  const syncFromEntry = function (isNewDocument) {
    const saved = loadNavTrack();
    const index = navStateIndex(window.history.state);
    if (index !== null) {
      navTrack.current = index;
      navTrack.max = Math.max(index, saved ? saved.max : index);
    } else if (isNewDocument) {
      navTrack.current = saved ? saved.current + 1 : 0;
      navTrack.max = navTrack.current;
      try {
        originalReplace.call(window.history, withNavIndex(window.history.state, navTrack.current), "");
      } catch (e) {
        // ignore
      }
    }
    saveNavTrack();
  };
  syncFromEntry(true);
  window.history.pushState = function (state, title, url) {
    const index = navTrack.current + 1;
    const result = originalPush.call(this, withNavIndex(state, index), title, url);
    navTrack.current = index;
    navTrack.max = index;
    saveNavTrack();
    notifyNavState();
    return result;
  };
  window.history.replaceState = function (state, title, url) {
    const result = originalReplace.call(this, withNavIndex(state, navTrack.current), title, url);
    notifyNavState();
    return result;
  };
  window.addEventListener("popstate", function (e) {
    const index = navStateIndex(e.state);
    if (index !== null) {
      const saved = loadNavTrack();
      navTrack.current = index;
      navTrack.max = Math.max(index, saved && !navStorageDirty ? saved.max : navTrack.max);
    } else {
      // A new fragment entry (location.hash = ...): it follows this one.
      navTrack.current += 1;
      navTrack.max = navTrack.current;
      try {
        originalReplace.call(window.history, withNavIndex(e.state, navTrack.current), "");
      } catch (err) {
        // ignore
      }
    }
    saveNavTrack();
    notifyNavState();
  });
  // Back/forward cache: the document resumes without running this script.
  window.addEventListener("pageshow", function (e) {
    if (e.persisted) {
      syncFromEntry(false);
      notifyNavState();
    }
  });
}

const settle = function (result) {
  // navigation.back()/forward() return { committed, finished } promises that
  // reject when a navigation is interrupted; nothing to report.
  if (result && result.committed) result.committed.catch(function () {});
  if (result && result.finished) result.finished.catch(function () {});
};

window.api.goBack = function () {
  if (hasNavigationApi) {
    if (nav.canGoBack) settle(nav.back());
  } else {
    window.history.back();
  }
};
window.api.goForward = function () {
  if (hasNavigationApi) {
    if (nav.canGoForward) settle(nav.forward());
  } else {
    window.history.forward();
  }
};
window.api.getNavigationState = function () {
  return Promise.resolve(navState());
};
window.api.onNavigationStateChange = function (cb) {
  navChannel.on(cb);
};
window.api.offNavigationStateChange = function (cb) {
  navChannel.off(cb);
};

// Ctrl+F (Cmd+F on macOS) opens the website's search, as Electron's window
// shortcut did. Only intercepted while the page listens for it.
const searchChannel = hostChannel("open-search", true);
const isMac = /Mac/.test(navigator.platform || navigator.userAgent || "");
window.addEventListener(
  "keydown",
  function (e) {
    if (searchChannel.count() === 0 || e.altKey || e.shiftKey || e.repeat) return;
    const modifier = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
    if (modifier && (e.key === "f" || e.key === "F")) {
      e.preventDefault();
      searchChannel.emit(undefined);
    }
  },
  true
);
window.api.onOpenSearch = function (cb) {
  searchChannel.on(cb);
};
window.api.offOpenSearch = function (cb) {
  searchChannel.off(cb);
};

// Placeholders for the deeplinks lane (bridge-js/30+), which may replace
// them. The listeners already work for host events `navigate` (payload: the
// URL string) and `wallet-connection` (payload: the connection data);
// deeplinks only needs to emit those and replace navigationReady with
// `Promise.all([hostChannel("navigate").ready(),
// hostChannel("wallet-connection").ready()]).then(() => invoke(<its command>))`.
window.api.onNavigate = function (cb) {
  hostChannel("navigate").on(cb);
};
window.api.offNavigate = function (cb) {
  hostChannel("navigate").off(cb);
};
window.api.onWalletConnection = function (cb) {
  hostChannel("wallet-connection").on(cb);
};
window.api.navigationReady = function () {
  return Promise.resolve();
};
