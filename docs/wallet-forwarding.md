# Browser wallet requests

A Desktop profile can sign in through a browser wallet. The wallet stays in the system browser. When the user approves a supported request, the host checks the response before giving the result to the page.

## Request and response

1. The site checks `getInfo().supportsWalletForwarding` before it calls [window.desktopWallet](../src-tauri/bridge-js/35-wallet.js).
2. [The host](../src-tauri/src/bridge/wallet.rs) checks the caller’s origin, the active profile, the wallet address and the requested operation.
3. [The forwarder](../src-tauri/src/bridge/wallet/forwarder.rs) signs a single-use request and opens the connector in the system browser. The browser displays the request for the user to review.
4. The browser returns the result through an app link. [The link handler](../src-tauri/src/deeplink.rs) sends wallet responses directly to the pending request.
5. The host checks the response before the request expires. It verifies a signature against the original payload. For a transaction, it looks up the hash and compares the transaction with the request.

## Supported operations

| Method | What the host checks |
| --- | --- |
| `personal_sign` | [Message formats](../src-tauri/src/bridge/wallet/messages.rs) for supported 6529 actions |
| `eth_signTypedData_v4` | [Domain, fields and types](../src-tauri/src/bridge/wallet/schemas.rs) for supported schemas |
| `eth_sendTransaction` | [Destination and call data](../src-tauri/src/bridge/wallet/transactions.rs) for approved contract calls |

Network operations have [additional rules](../src-tauri/src/bridge/wallet/network.rs). The host checks [market orders](../src-tauri/src/bridge/wallet/market.rs) and [Safe transactions](../src-tauri/src/bridge/wallet/safe_tx.rs) against their own formats. The host refuses unsupported requests before it opens the browser.

## Pending requests

Only one request can be active at a time. The page can call `status()` to check progress or `reopen()` to show the same pending request again. Cancellation stops a pending wallet prompt. Once the host starts checking a transaction hash, the page cannot cancel that check.

## What a transaction hash means

For `eth_sendTransaction`, the [transaction lookup](../src-tauri/src/bridge/wallet/rpc.rs) returns a matching hash when a node sees the requested transaction. It can still be pending. If the node reports a block, its number must be at least the block number observed when the request began. Without that starting number, the host leaves the result unconfirmed.

The host stops checking after a match. A hash alone tells you nothing about execution or finality. The site must check the receipt and the current block before showing success. If the network replaces a block, the site must refresh affected data and remove results that left the chain. Show finality only after the network confirms it. Never repeat a write to refresh the display.

## Find a transaction after a reload

Desktop saves the latest transaction ID with the encrypted profile before checking it. A slow or unavailable lookup leaves the result unconfirmed. After a reload, the site can read `lastTransaction` from `status()` for the active account and show the transaction link. The bridge remembers when it delivered the result so a later reload can skip the notice. Check that ID on the network before deciding what to do next. Restoring the result sends no transaction. Removing the profile also removes its saved result.

## Tests

[The Rust tests](../src-tauri/src/bridge/wallet/tests.rs) use example messages, transactions and responses. [The JavaScript tests](../tests/bridge/wallet.test.mjs) check the page’s view of the request. Neither suite needs a funded wallet. The separate [WalletConnect harness](../tests/wallet-e2e/README.md) exercises a different connection path.
