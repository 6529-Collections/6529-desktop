# Reviewing 6529 Desktop

The Rust host starts the bundled website, handles requests from its main
window and stops its child processes on exit. Start with the part of the
app the change affects.

| Change | Review |
| --- | --- |
| Window or navigation | Check the [origin and frame rules](docs/frames.md) and the tests in [tests/bridge](tests/bridge). |
| Native command | Match its registration, permission and JavaScript caller. Check what the caller can read or change. |
| Sign-in or wallet | Check cancellation, account changes and refusal. Keep signing material out of the page and logs. |
| Local server or Core | Check startup failure, restart and [shutdown](docs/child-lifeline.md). |
| Updates or packaging | Check the [release list](docs/updates.md), platform selection and handling of an invalid download. |
| Network activity | Check block replacement, loss of a previously displayed result and finality. |

## Merge a change

Review the exact commit and the results of [the required checks](CONTRIBUTING.md).
Resolve feedback before merging. Approve another contributor’s change when
you accept it. A maintainer who wrote the change can merge it without a
second approval or a self-review.

[AGENTS.md](AGENTS.md) explains how to check merge access and select the
reviewed commit. A merge changes the source. Signing an installer or publishing
a new version requires separate authorization.
