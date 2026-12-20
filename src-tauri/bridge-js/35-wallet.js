// OWNER: wallet-forwarding. window.desktopWallet: signature requests and
// allow-listed transactions of a profile that signed in with a browser
// wallet, forwarded by the host to the system browser (src/bridge/wallet.rs,
// docs/wallet-forwarding.md).
//
// The page never sees the request id, the browser URL or any key: the host
// keeps them, opens the browser itself and consumes the answer link itself.
// getInfo().supportsWalletForwarding === true advertises this object.

const walletStatusChannel = hostChannel("desktop-wallet-request");
const walletLateChannel = hostChannel("desktop-wallet-late-transaction");

const walletListen = function (channel, callback) {
  if (typeof callback !== "function") return function () {};
  const listener = function (_event, payload) {
    callback(payload);
  };
  channel.on(listener);
  return function () {
    channel.off(listener);
  };
};

const walletFailure = function () {
  return { ok: false, code: "failed" };
};

const desktopWallet = {
  /**
   * Forwards `{ method, params, address, chainId, context? }` (EIP-1193 method and
   * params: personal_sign, eth_signTypedData_v4, or eth_sendTransaction with
   * one canonical `{ from, to, data, value }` object). Resolves, never
   * rejects, with `{ ok: true, value }` (the verified signature, or the
   * transaction hash once the host found it on chain) or
   * `{ ok: false, code, reason?, transactionHash? }`; codes: rejected,
   * cancelled, expired, busy, invalid, unsupported, not-signed-in,
   * wrong-account, wrong-chain, refused, failed, unverified.
   * `transactionHash` comes only with `unverified` (the wallet reports a
   * transaction the host could not see yet: it may have been sent, never
   * retry blindly) and `failed` / `transaction-mismatch`.
   */
  request: function (request) {
    return invoke("wallet_request", { request: request === undefined ? null : request }).then(
      function (response) {
        return response && typeof response === "object" ? response : walletFailure();
      },
      walletFailure
    );
  },
  /** Cancels the request in flight (it resolves with code "cancelled"). */
  cancel: function () {
    return invoke("wallet_request_cancel").then(function () {
      return undefined;
    });
  },
  /** Opens the request's browser page again (the user closed the tab). */
  reopen: function () {
    return invoke("wallet_request_reopen").then(function () {
      return undefined;
    });
  },
  /**
   * `{ version: 1, methods: [...], context: true, transactionRules, safeTx,
   * networkSignatures, marketOrders }`: what this host forwards; `context: true` means a
   * personal_sign request may carry `context`; `transactionRules` is the
   * SHA-256 of the host's transaction allow-list (send transactions only
   * when it equals yours); `safeTx` the SHA-256 of its SafeTx table (ask for
   * Safe transactions only when it equals yours); `networkSignatures` the
   * SHA-256 of its 6529 Network table (ask for 6529 Network signatures only
   * when it equals yours); `marketOrders` the SHA-256 of its market table
   * (forward trades only when it equals yours).
   */
  capabilities: function () {
    return invoke("wallet_capabilities");
  },
  /**
   * `{ pending: false }` or `{ pending: true, code, method, expiresAt }`,
   * plus `verifying: true` while a returned transaction hash is checked.
   */
  status: function () {
    return invoke("wallet_request_status");
  },
  /**
   * Calls `callback(status)` (shape as status()) when a request starts or
   * ends; `status.code` is the matching code the browser page also shows.
   * Returns a function that removes the listener.
   */
  onStatusChange: function (callback) {
    return walletListen(walletStatusChannel, callback);
  },
  /**
   * Calls `callback(result)` when a transaction hash arrives that no
   * waiting request could receive: its request had ended (expired or
   * cancelled) or a new page loaded while it was checked. `result` has the
   * request answer's shape plus `chainId`. Returns a function that removes
   * the listener.
   */
  onLateTransaction: function (callback) {
    return walletListen(walletLateChannel, callback);
  },
};

Object.defineProperty(window, "desktopWallet", {
  value: Object.freeze(desktopWallet),
  writable: false,
  configurable: false,
  enumerable: true,
});
