// Unit test for bridge-js/22-nav.js without the Navigation API (WKWebView on
// macOS 12-15): a simulated history with same-document entries, full
// document loads, reloads and back/forward.
//   node --test tests/bridge/nav-history.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../../src-tauri/bridge-js/22-nav.js", import.meta.url), "utf8");

/** A browser tab: a history shared by documents, a sessionStorage, and a way to load a document. */
function makeTab(navigation) {
  const entries = [];
  let index = -1;
  const session = new Map();
  let doc = null;
  const tab = {
    entries,
    get index() { return index; },
    load(url, { fresh = true } = {}) {
      // A new document. `fresh`: a new entry (link, location.href); else the
      // current entry is reloaded or traversed to (keeps its state).
      if (fresh) {
        entries.splice(index + 1);
        entries.push({ state: null, url });
        index = entries.length - 1;
      }
      doc = makeDocument();
      return doc;
    },
    fragment(url) {
      entries.splice(index + 1);
      entries.push({ state: null, url, doc: entries[index].doc });
      index += 1;
      doc.dispatch("popstate", { state: null });
    },
    async back() { await tab.go(-1); },
    async forward() { await tab.go(1); },
    async go(delta) {
      const target = index + delta;
      if (target < 0 || target >= entries.length) return;
      const crossDocument = entries[target].doc !== entries[index].doc;
      index = target;
      if (crossDocument) tab.load(entries[index].url, { fresh: false });
      else doc.dispatch("popstate", { state: entries[index].state });
      await new Promise((r) => setTimeout(r, 5));
    },
    get api() { return doc.window.api; },
  };
  function makeDocument() {
    const listeners = {};
    const window = {
      api: {},
      navigation,
      sessionStorage: {
        getItem: (k) => (session.has(k) ? session.get(k) : null),
        setItem: (k, v) => {
          if (tab.failWrites) throw new Error("Storage full");
          session.set(k, String(v));
        },
      },
      addEventListener: (type, cb) => (listeners[type] ||= []).push(cb),
      history: {
        get state() { return entries[index].state; },
        get length() { return entries.length; },
        pushState(state, _t, url) {
          entries.splice(index + 1);
          entries.push({ state: structuredClone(state), url: url || entries[index].url, doc: entries[index].doc });
          index += 1;
        },
        replaceState(state, _t, url) {
          entries[index].state = structuredClone(state);
          if (url) entries[index].url = url;
        },
        back: () => tab.back(),
        forward: () => tab.forward(),
      },
    };
    const docId = Symbol("doc");
    entries[index].doc = entries[index].doc || docId;
    const channels = new Map();
    const hostChannel = (name) => {
      if (!channels.has(name)) {
        const cbs = new Set();
        channels.set(name, { on: (cb) => cbs.add(cb), off: (cb) => cbs.delete(cb), emit: (p) => cbs.forEach((cb) => cb({}, p)), count: () => cbs.size, ready: () => Promise.resolve() });
      }
      return channels.get(name);
    };
    const navigator = { platform: "MacIntel", userAgent: "Macintosh" };
    new Function("window", "hostChannel", "navigator", source)(window, hostChannel, navigator);
    return { window, dispatch: (type, e) => (listeners[type] || []).forEach((cb) => cb(e)) };
  }
  return tab;
}

const state = (tab) => tab.api.getNavigationState();
const tick = () => new Promise((r) => setTimeout(r, 20));

test("push / back / forward / new push drops forward entries", async () => {
  const tab = makeTab();
  const d = tab.load("/");
  const h = d.window.history;
  h.pushState({ __NA: true, tree: [1] }, "", "/a");
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: false });
  assert.equal(h.state.__NA, true, "the page's own state is kept");
  h.pushState(null, "", "/b");
  tab.api.goBack();
  await tick();
  tab.api.goBack();
  await tick();
  assert.equal(tab.index, 0);
  assert.deepEqual(await state(tab), { canGoBack: false, canGoForward: true });
  tab.api.goForward();
  await tick();
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: true });
  h.pushState(null, "", "/c");
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: false });
});

test("goBack / goForward through window.api fire nav-state-change", async () => {
  const tab = makeTab();
  const d = tab.load("/");
  const seen = [];
  tab.api.onNavigationStateChange((_e, s) => seen.push(s));
  d.window.history.pushState(null, "", "/#selftest-nav");
  await new Promise((r) => setTimeout(r, 5));
  tab.api.goBack();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(seen.at(-1), { canGoBack: false, canGoForward: true });
  tab.api.goForward();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(seen.at(-1), { canGoBack: true, canGoForward: false });
});

test("full document loads, reload and back to an earlier document", async () => {
  const tab = makeTab();
  let d = tab.load("/");
  d.window.history.pushState(null, "", "/a");
  d = tab.load("/core/core-info"); // a link that loads a new document
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: false });
  d = tab.load("/core/core-info", { fresh: false }); // reload
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: false });
  await tab.back(); // to /a, in the first document (reloaded: no bfcache here)
  assert.equal(tab.entries[tab.index].url, "/a");
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: true });
  await tab.back();
  assert.deepEqual(await state(tab), { canGoBack: false, canGoForward: true });
});

test("Back keeps Forward when storage reads succeed but writes fail", async () => {
  const tab = makeTab();
  const h = tab.load("/").window.history;
  tab.failWrites = true;
  h.pushState(null, "", "/b");
  tab.api.goBack();
  await tick();
  assert.equal((await state(tab)).canGoForward, true);
  tab.api.goForward();
  await tick();
  assert.equal((await state(tab)).canGoBack, true);
});

test("a partial Navigation API still supports Forward", async () => {
  const tab = makeTab({ canGoBack: true, back() {} });
  const d = tab.load("/");
  d.window.history.pushState(null, "", "/next");
  await tab.back();
  assert.equal((await state(tab)).canGoForward, true);
  tab.api.goForward();
  await tick();
  assert.equal(tab.index, 1);
});

test("fragment navigation without pushState counts as a new entry", async () => {
  const tab = makeTab();
  const d = tab.load("/");
  // location.hash = "x": the browser adds an entry with null state, then popstate.
  tab.fragment("/#x");
  assert.equal(tab.entries[1].state.__6529NavIndex, 1, "the new entry is stamped");
  await tab.back();
  assert.deepEqual(await state(tab), { canGoBack: false, canGoForward: true });
  await tab.forward();
  assert.deepEqual(await state(tab), { canGoBack: true, canGoForward: false });
});
