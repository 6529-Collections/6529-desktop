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

// A frozen bridge cannot be instrumented by the page. Report only the
// method name, even when the caller handles a rejected host promise.
const walletResult = function (method, promise) {
  return promise.catch(function (error) {
    console.error("[6529 Desktop] window.desktopWallet." + method + " failed");
    throw error;
  });
};
const walletStatus = function (hash) {
  return walletResult("status", invoke("wallet_request_status", hash ? { acknowledged: hash } : {}));
};
const acknowledgeTransaction = function (hash) {
  if (!hash) return;
  // The caller must get the response before we mark it delivered. A page
  // that goes away before this turn can recover it on the next load.
  setTimeout(function () {
    walletStatus(hash).catch(function () {});
  }, 0);
};

// Subscribe before reading the signed-in account's last transaction.
let resultGeneration = 0;
let lastReported;
let recoverWhenIdle = false;
var recoverWalletResult = function () {
  const generation = ++resultGeneration;
  if (!walletLateChannel.count()) return;
  Promise.all([walletLateChannel.ready(), walletStatusChannel.ready()]).then(function () {
    return desktopWallet.status();
  }).then(function (state) {
    if (generation !== resultGeneration || !state) return;
    recoverWhenIdle = !!state.pending;
    if (state.pending) return;
    const event = state.lastTransaction;
    if (!event) {
      lastReported = undefined;
      return;
    }
    const hash = event.transactionHash || event.value;
    if (hash && !event.delivered && hash !== lastReported) {
      lastReported = hash;
      walletLateChannel.emit(event);
    }
  }).catch(function () {}); // The channel or walletResult logged the failure.
};

const recoverOnIdle = function (_event, payload) {
  if (!payload.pending && recoverWhenIdle) {
    recoverWhenIdle = false;
    recoverWalletResult();
  }
};

const walletListen = function (channel, callback) {
  if (typeof callback !== "function") return function () {};
  const listener = function (_event, payload) {
    if (channel === walletLateChannel) {
      recoverWhenIdle = false;
      resultGeneration++;
      lastReported = payload.transactionHash || payload.value;
    }
    callback(payload);
    if (channel === walletLateChannel) acknowledgeTransaction(lastReported);
  };
  channel.on(listener);
  return function () {
    channel.off(listener);
  };
};

const walletFailure = function () {
  console.error("[6529 Desktop] window.desktopWallet.request failed");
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
        if (request && request.method === "eth_sendTransaction" && response) {
          lastReported = response.transactionHash || response.value;
          acknowledgeTransaction(lastReported);
        }
        return response && typeof response === "object" ? response : walletFailure();
      },
      walletFailure
    );
  },
  /** Cancels the request in flight (it resolves with code "cancelled"). */
  cancel: function () {
    return walletResult("cancel", invoke("wallet_request_cancel")).then(function () {
      return undefined;
    });
  },
  /** Opens the request's browser page again (the user closed the tab). */
  reopen: function () {
    return walletResult("reopen", invoke("wallet_request_reopen")).then(function () {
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
    return walletResult("capabilities", invoke("wallet_capabilities"));
  },
  /**
   * `{ pending: false }` or `{ pending: true, code, method, expiresAt }`,
   * with an optional lastTransaction for the active profile when idle,
   * or `verifying: true` while a returned transaction hash is checked.
   */
  status: function () {
    return walletStatus();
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
    if (typeof callback !== "function") return function () {};
    const off = walletListen(walletLateChannel, callback);
    walletStatusChannel.on(recoverOnIdle);
    recoverWalletResult();
    return function () {
      off();
      if (!walletLateChannel.count()) walletStatusChannel.off(recoverOnIdle);
    };
  },
};

Object.defineProperty(window, "desktopWallet", {
  value: Object.freeze(desktopWallet),
  writable: false,
  configurable: false,
  enumerable: true,
});
