// Resolve the current page language on each request. The bridge wraps these
// scripts in a shared function. Only a bundled locale can reach a prompt.
var desktopLocale = function (language) {
  if (!language) return null;
  try {
    const tag = new Intl.Locale(language);
    if (Object.prototype.hasOwnProperty.call(linkLimitText, tag.baseName)) return tag.baseName;
    const requested = tag.maximize();
    for (const locale of Object.keys(linkLimitText)) {
      const candidate = new Intl.Locale(locale).maximize();
      if (candidate.baseName === requested.baseName) return locale;
    }
  } catch {
    // Missing catalogs and malformed tags use the original English.
  }
  return null;
};
