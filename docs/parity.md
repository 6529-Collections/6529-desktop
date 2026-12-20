# Comparing Desktop with the website

[The parity suite](../tests/parity) compares pages in a running Desktop build
with the same routes on 6529.io. A development window showing the sample
site cannot answer whether the bundled website works.

## Inputs

Record the Desktop commit, website revision, operating system, viewport
and sign-in state. Compare like profiles. A deployed change on the website
can explain a difference even if the host has not changed.

## Results

[The route list](../tests/parity/routes.mjs) selects the pages.
[The runner](../tests/parity/run.mjs) records what loads, including page
errors, failed requests and screenshots. [The comparison](../tests/parity/compare.mjs)
classifies the results. Keep screenshots and raw traces local. They can
contain account data.

Check the [bridge surface](../tests/parity/bridge-surface.mjs) separately.
A page can render correctly even when a native command fails.
[The connection check](../tests/parity/connect-flow.mjs) covers the sign-in
prompt. It does not establish that a wallet can complete a transaction.

## Check the classifier

From the repository root, run the unit tests with Node.js.

```sh
node --test tests/parity/classify.test.mjs
```

The tests use examples of page failures and expected differences.
If a test fails, inspect its input and the classification before changing
which failures the report counts.
