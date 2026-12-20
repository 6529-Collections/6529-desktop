# WalletConnect test harness

The harness exercises the website’s WalletConnect connector in a running
Windows app. It uses a scripted wallet in place of a phone. [Browser
wallet forwarding](../../docs/wallet-forwarding.md) has its own tests.

## When to use it

This is a manual integration test. It can sign messages and broadcast
a transaction on Sepolia. The [scenario](scenario.mjs) includes a sign-in,
a refused mainnet transaction, a Sepolia transfer and a session restore.
Run it only with explicit permission for that test.

Use a dedicated test machine, a disposable test profile and a wallet created
solely for testing. Keep credentials and output outside the repository.
Never use a production wallet. Treat debug ports, local control endpoints
and pairing data as sensitive.

## Components

- [harness.mjs](harness.mjs) starts the app, attaches the page guard and
  records the session.
- [wc-wallet.mjs](wc-wallet.mjs) handles wallet requests and checks the
  target network before sending a transaction.
- [modules.mjs](modules.mjs) locates the dependencies in
  [package.json](package.json).

The page guard limits requests made by the page. It does not control
native network activity. Stop the test if the guard fails to attach
before the app loads. Keep raw traces local.

For an ordinary contribution, run [the local checks](../../CONTRIBUTING.md#test-a-change)
without pairing a wallet.
