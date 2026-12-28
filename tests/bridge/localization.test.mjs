import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const read = (path) => readFileSync(new URL("../../src-tauri/" + path, import.meta.url), "utf8");
const data = (file, declaration) => {
  const source = read(file).trim();
  assert.ok(source.startsWith(declaration) && source.endsWith(";"));
  return JSON.parse(source.slice(declaration.length, -1));
};
const startup = data("frontend/startup-text.js", "const startupMessages = ");
const limits = data("bridge-js/01-link-text.js", "var linkLimitText = ");
const prompts = JSON.parse(read("src/bridge/prompts.json"));
const locales = Object.keys(startup);
const rtl = new Set(["ar", "fa-IR", "he-IL", "ur-PK"]);
const codeNames = ["unreadable", "missing", "invalid", "disk-full", "save", "no-port", "busy", "reserved"];

test("startup, link notices and native prompts cover the same languages", () => {
  assert.equal(locales.length, 76);
  for (const table of [startup, limits, prompts]) {
    assert.deepEqual(Object.keys(table).sort(), [...locales].sort());
    for (const [locale, row] of Object.entries(table)) {
      assert.deepEqual(Object.keys(row).sort(), Object.keys(table["en-US"]).sort());
      for (const [key, value] of Object.entries(row)) {
        assert.ok(value.trim() && value.trim() === value, locale + key);
        assert.doesNotMatch(value, /[\p{Cc}\u2028-\u202E\u2066-\u2069<>]/u, locale + key);
        for (const name of ["6529 Desktop", "web-server.log"]) {
          if (table["en-US"][key].includes(name)) assert.ok(value.includes(name), locale + key);
        }
      }
    }
  }
  for (const locale of locales) {
    assert.equal(limits[locale].dir, rtl.has(locale) ? "rtl" : "ltr");
    assert.equal(startup[locale].dir, limits[locale].dir);
    assert.equal(prompts[locale].beta, startup[locale].beta);
    for (const keys of [["share", "shareEncrypted"], ["cancel", "continue"], ["mobile", "computer"],
      ["checkOff", "checkOn", "checkSame"], ["autoOff", "autoOn", "autoSame"]]) {
      assert.equal(new Set(keys.map((key) => prompts[locale][key])).size, keys.length, locale + keys[0]);
    }
  }
});

test("recovery keeps account data private and describes unavailable ports", () => {
  for (const key of ["paste", "serverError"]) {
    assert.match(startup["zu-ZA"][key], /akhawunti/);
  }
  for (const key of ["missing", "invalid"]) {
    assert.doesNotMatch(startup["zu-ZA"][key], /iyeke ukuvikela/);
  }
  for (const [locale, price] of [
    ["cy-GB", /rhad ac am ddim/], ["gu-IN", /મફત/], ["hi-IN", /मुफ़?्त/],
    ["ms-MY", /percuma/], ["jv-ID", /gratis/],
  ]) assert.doesNotMatch(startup[locale]["no-port"], price);
});

function load(languages, search, error = true) {
  const nodes = {};
  const get = (selector) => nodes[selector] ??= {
    hidden: true, textContent: "", replaceChildren(...parts) { this.parts = parts; }, addEventListener(type, listener) { this[type] = listener; }, focus() {},
  };
  const document = {
    documentElement: {},
    querySelector: get,
    getElementById: (id) => !error && ["detail", "switch"].includes(id) ? null : get("#" + id),
  };
  const window = { location: { search } };
  const context = vm.createContext({ window, document, navigator: { languages }, startupMessages: startup });
  vm.runInContext(read("frontend/startup.js"), context);
  if (error) vm.runInContext(read("frontend/error.js"), context);
  return { get, html: document.documentElement };
}

test("startup and recovery use the first supported system language and isolate log paths", () => {
  for (const page of ["index", "error"]) {
    assert.match(read("frontend/" + page + ".html"), /startup-text\.js" defer><\/script>\s*<script src="startup\.js" defer>/);
  }
  assert.equal(read("frontend/error.html").match(/<code dir="ltr"(?: id="(?:primary|xdg)")?>/g).length, 4);
  for (const [preferences, locale] of [
    [["?", "sr-Latn", "de-AT"], "de-DE"], [["zh-TW"], "zh-Hant"], [["zh-CN"], "zh-Hans"],
    [["no"], "nb-NO"], [["pt-PT"], "pt-BR"], [["en-CA"], "en-US"], [["ar-EG"], "ar"], [["xx"], "en-US"],
  ]) {
    const { html, get } = load(preferences, "", false);
    assert.equal(html.lang, locale);
    assert.equal(get("main p").textContent, startup[locale].starting);
  }
  for (const locale of locales) {
    const { html, get } = load([locale], "?busy");
    assert.equal(html.lang, locale);
    assert.equal(html.dir, startup[locale].dir);
    assert.equal(get("#detail").textContent, startup[locale].busy);
    assert.equal(get("#beta").hidden, locale.startsWith("en-"));
    assert.ok(startup[locale].linuxPaths.includes("XDG_DATA_HOME"));
    const paths = get("#linuxPaths").parts;
    assert.equal(paths.filter((part) => part === get("#primary")).length, 1);
    assert.equal(paths.filter((part) => part === get("#xdg")).length, 1);
    assert.equal(paths.map((part) => part === get("#primary") ? "{primary}" :
      part === get("#xdg") ? "{xdg}" : part).join(""), startup[locale].linuxPaths);
    if (locale.startsWith("en-")) continue;
    assert.equal(get("#switch").textContent, "English (US)");
    get("#switch").click();
    assert.equal(get("#detail").textContent, startup["en-US"].busy);
    assert.equal(html.dir, "ltr");
    get("#switch").click();
    assert.equal(html.lang, locale);
    assert.equal(get("#detail").textContent, startup[locale].busy);
  }
});

test("recovery codes, English comparison and local redaction preserve the selected advice", () => {
  for (const key of codeNames) {
    const { get } = load(["he-IL"], "?" + key);
    assert.equal(get("#detail").textContent, startup["he-IL"][key]);
    assert.equal(get("#logs").hidden, key !== "busy");
  }
  const { get } = load(["ko-KR"], "?__proto__");
  assert.equal(get("#detail").hidden, true);
  assert.equal(get("main p").textContent, startup["ko-KR"].serverError);
  get("#excerpt").value = "test@example.org";
  get("#redact").click();
  assert.equal(get("#review").textContent, startup["ko-KR"].review);
  get("#switch").click();
  assert.equal(get("#excerpt").value, "[email]");
  assert.equal(get("#review").textContent, startup["en-US"].review);
});

test("native prompts read the current page language separately from the request", async () => {
  const calls = [];
  const window = { document: { documentElement: { lang: "he-il" } } };
  const context = vm.createContext({
    window,
    invoke: async (command, args) => calls.push([command, args]),
    hostChannel: () => ({}),
  });
  vm.runInContext(read("bridge-js/01-link-text.js"), context);
  vm.runInContext(read("bridge-js/02-page-locale.js"), context);
  for (const tag of locales) assert.equal(context.desktopLocale(tag), tag);
  for (const [tag, locale] of [["fr", "fr-FR"], ["fr-fr", "fr-FR"], ["zh-TW", "zh-Hant"],
    ["ja", "ja-JP"], ["invalid tag", null], ["sr-Latn", null], ["constructor", null]]) {
    assert.equal(context.desktopLocale(tag), locale);
  }
  vm.runInContext(read("bridge-js/10-native-auth.js"), context);
  vm.runInContext(read("bridge-js/24-updater.js"), context);
  const request = { target_client_type: "desktop" };
  await window.nativeAuth.createConnectionShare(request);
  window.document.documentElement.lang = "zh-Hant";
  await window.updater.setSettings({ check: false, auto: true, locale: "bad" });
  assert.deepEqual(JSON.parse(JSON.stringify(calls)), [
    ["native_auth_connection_share", { request, locale: "he-IL" }],
    ["updater_set_settings", { check: false, auto: true, locale: "zh-Hant" }],
  ]);
});

test("Chinese, Hebrew and Korean prompts identify opposite actions and unchanged settings", () => {
  for (const [locale, cancel, proceed, off, on, same, safety] of [
    ["zh-Hans", "取消", "继续", "关闭", "开启", "不变", "自行安装安全更新"],
    ["zh-Hant", "取消", "繼續", "關閉", "開啟", "不變", "自行安裝安全性更新"],
    ["ko-KR", "취소", "계속", "끕니다", "켭니다", "변경하지 않습니다", "직접 설치해야 합니다"],
    ["he-IL", "ביטול", "המשך", "כבה", "הפעל", "ללא שינוי", "בעצמך"],
  ]) {
    const row = prompts[locale];
    assert.equal(row.cancel, cancel);
    assert.equal(row.continue, proceed);
    for (const action of ["check", "auto"]) {
      assert.ok(row[action + "Off"].includes(off), locale);
      assert.ok(row[action + "On"].includes(on), locale);
      assert.ok(row[action + "Same"].includes(same), locale);
    }
    assert.ok(row.security.includes(safety), locale);
  }
});
