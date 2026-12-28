# Test the installed language picker

Run these checks in the installed Desktop app. An earlier build listed every language but showed blank flags after an upgrade. The embedded browser had kept an older image in its cache.

## Prepare two profiles

Use disposable profiles. Stay signed out and leave wallets disconnected. Record the operating system version, CPU architecture, package name and digest for each run.

1. **Upgrade.** Open the previous public version. Open the picker, verify a flag is visible and choose a language. Quit normally. Install the candidate over that version. Keep the profile, local origin and browser cache. Confirm the same choice is still selected.
2. **Fresh install.** Install the same candidate with a new profile and no existing cache. Check that Automatic is selected.

For RC14, start the upgrade on RC12, the previous version offered to users. RC14 has 76 language choices plus Automatic.

## Check both profiles

- Open the picker and use the keyboard to reach Automatic and every language in the bundled website. Check the visible focus indicator and scroll position at each step. Each row must stay clear of the title bar.
- Inspect the rendered flag beside every language. Compare each image with the expected flag. In RC14, pay particular attention to Arabic, Basque, Hebrew, Lithuanian and Urdu. A successful download alone cannot tell you which flags appear.
- Press Escape. Confirm the picker closes, focus returns to the button and the choice stays the same.
- Choose Basque. Check the translated controls. Open the translation warning and read the message. Press Escape and confirm that focus returns to the warning button.
- Repeat with Persian. Check the translated text, right-to-left layout and keyboard navigation.
- Reload and check that Persian remains selected. Quit and reopen the app. Check the choice again.
- Switch to English (US). Confirm the layout returns to left-to-right and the warning disappears. Choose Automatic and confirm the picker marks it as selected, even if the language stays English.

## Record each result

Record a pass, failure or untested result for every cell. Note the exact step for each failure or gap. In the release record, include the versions, package details, number of flags checked and any evidence from the disposable profiles. Keep private logs and screenshots out of public reports.

| Platform | Package | Upgrade | Fresh install |
| --- | --- | --- | --- |
| Windows x64 | Installer | Untested | Untested |
| macOS on Apple silicon | Disk image | Untested | Untested |
| macOS on Intel | Disk image | Untested | Untested |
| Linux x86-64 | AppImage | Untested | Untested |

Return to the [release checks](release-checklist.md).
