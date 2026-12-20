# Measuring startup on Windows

The [measurement scripts](../dev/perf) record when the first window appears
and when the website finishes loading. Those events can be seconds apart.
A faster placeholder does not establish that the user can interact sooner.

## Record the conditions

Record the Desktop version, website revision, platform, hardware and
sign-in state. Separate the first launch after installation from a launch
that reuses the webview cache. Use the same page and the same build type
for both sides of a comparison.

## Interpret the measurements

[The launch script](../dev/perf/measure.mjs) observes the app and webview.
[The sampler](../dev/perf/sample.ps1) measures processes on Windows.
[The report script](../dev/perf/summarize.py) summarizes the runs.

Compare the host’s startup log with the first visible window, the first
response from the local server and the first page load. A delay before
the server answers and a delay while rendering the page have different
causes. Report the number of runs and the spread alongside the median.
Keep raw process records off GitHub.
