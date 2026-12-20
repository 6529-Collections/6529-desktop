// OWNER: parity-gate (compatibility shim; remove once the renderer no longer
// sniffs the user agent).
//
// The desktop renderer (6529-core's fork of the website) detects 6529 Desktop
// in two ways: isElectron() checks `typeof window.api === "object"` (the
// bridge satisfies it), but several modules test
// `navigator.userAgent.includes("Electron")` directly. Without that token the
// app takes web code paths:
// - WagmiSetup does not load the wallet stack at start-up, so the Connect
//   dialog's Seed Wallet / Browser / Third-Party groups are empty and nobody
//   can sign in;
// - encrypted-message devices register as "web" instead of "desktop";
// - NFT lookups try the local Alchemy routes (no key in the desktop build)
//   before the backend proxy;
// - the QR / connection-sharing pages and usage telemetry treat the app as a
//   browser.
// So the page's navigator.userAgent gains an "Electron/0" token, as Electron
// builds had. Only page JavaScript sees it: the HTTP User-Agent header is
// unchanged.
(function () {
  var desc = Object.getOwnPropertyDescriptor(Navigator.prototype, "userAgent");
  if (!desc || typeof desc.get !== "function") return;
  var original = desc.get;
  Object.defineProperty(Navigator.prototype, "userAgent", {
    configurable: true,
    enumerable: desc.enumerable,
    get: function () {
      var ua = original.call(this);
      return ua.indexOf("Electron") === -1 ? ua + " 6529Desktop Electron/0" : ua;
    },
  });
})();
