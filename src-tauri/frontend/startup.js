(function () {
  "use strict";

  // The website opens on a different origin. Match its automatic language
  // selection before its stored preferences are available.
  const supported = Object.keys(startupMessages);
  function match(preference) {
    if (!preference) return;
    try {
      const requested = new Intl.Locale(preference);
      const exact = supported.find((tag) => tag === requested.baseName);
      if (exact) return exact;
      const language = requested.language === "no" ? "nb" : requested.language;
      const script = requested.maximize().script;
      if (language === "zh") return supported.find((tag) => tag === "zh-" + script);
      if (script !== new Intl.Locale(language).maximize().script) return;
      if (language === "en") return requested.region === "GB" ? "en-GB" : "en-US";
      const choices = supported.filter((tag) => tag === language || tag.startsWith(language + "-"));
      return choices.find((tag) => tag === language + "-" + requested.region) ||
        (choices.length === 1 ? choices[0] : undefined);
    } catch {
      // Ignore an invalid preference and try the next one.
    }
  }

  const locales = [...(navigator.languages || []), navigator.language];
  const preferred = locales.map(match).find(Boolean) || "en-US";
  const recovery = document.getElementById("detail");
  const toggle = document.getElementById("switch");
  const beta = document.getElementById("beta");
  const text = (selector, value) => { document.querySelector(selector).textContent = value; };

  function render(language) {
    const copy = startupMessages[language];
    window.startupText = copy;
    document.documentElement.lang = language;
    document.documentElement.dir = copy.dir;
    beta.hidden = language.startsWith("en-");
    beta.textContent = copy.beta;
    if (!recovery) {
      text("main p", copy.starting);
      return;
    }
    text("main h1", copy.startError);
    text("main p", copy.serverError);
    text("#logs h2", copy.logs);
    // Translators choose the order. Keep the paths as isolated code nodes.
    const parts = copy.linuxPaths.split(/(\{primary\}|\{xdg\})/).map((part) => {
      if (part === "{primary}") return document.getElementById("primary");
      if (part === "{xdg}") return document.getElementById("xdg");
      return part;
    });
    document.getElementById("linuxPaths").replaceChildren(...parts);
    text("summary", copy.prepare);
    text("details p", copy.paste);
    text("label", copy.excerpt);
    text("#redact", copy.redact);
    if (document.getElementById("review").textContent) text("#review", copy.review);
    if (!recovery.hidden) recovery.textContent = copy[window.recoveryKey];
    if (preferred.startsWith("en-")) return;
    const other = language === preferred ? "en-US" : preferred;
    toggle.lang = other;
    toggle.dir = startupMessages[other].dir;
    toggle.textContent = other === "en-US" ? "English (US)" :
      typeof Intl.DisplayNames === "function"
        ? new Intl.DisplayNames([other], { type: "language" }).of(other) : other;
    toggle.hidden = false;
  }

  render(preferred);
  toggle?.addEventListener("click", () => render(toggle.lang));
})();
