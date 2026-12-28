# Test the installed language picker

Run these checks in the installed Desktop app. An earlier build listed every language but showed blank flags after an upgrade. The embedded browser had kept an older image in its cache.

## Prepare two profiles

Use disposable profiles. Stay signed out and leave wallets disconnected. Record the operating system version, CPU architecture, package name and digest for each run.

1. **Upgrade.** Open the previous public version. Open the picker, verify a flag is visible and choose a language. Quit normally. Install the candidate over that version. Keep the profile, local origin and browser cache. Confirm the same choice is still selected.
2. **Fresh install.** Install the same candidate with a new profile and no existing cache. Check that Automatic is selected.

Match the count to the language list in the bundled website. For example, RC14 had 76 language choices plus Automatic. Its upgrade test started on RC12, the previous version offered to users.

## Check both profiles

- Open the picker and use the keyboard to reach Automatic and every language in the bundled website. Check the visible focus indicator and scroll position at each step. Each row must stay clear of the title bar.
- Read each visible language name and inspect its flag. Compare each image with the expected flag. In RC14, pay particular attention to Arabic, Basque, Hebrew, Lithuanian and Urdu. A successful download alone cannot tell you which flags appear.
- Press Escape. Confirm the picker closes, focus returns to the button and the choice stays the same.
- Click the button again with the mouse. Press Escape, then Enter. Check that the picker reopens with the same language selected.
- Choose Basque. Check the translated controls. Open the translation warning and read the message. Press Escape and confirm that focus returns to the warning button.
- Repeat with Persian. Check the translated text, right-to-left layout and keyboard navigation.
- Reload and check that Persian remains selected. Quit and reopen the app. Check the choice again.
- Switch to English (US). Confirm the layout returns to left-to-right and the warning disappears. Choose Automatic and confirm the picker marks it as selected, even if the language stays English.

## If a language name appears as boxes on Linux

Check whether the system has a font for that script. On a minimal Ubuntu installation, Japanese, Korean and Chinese can appear as boxes even when accessibility tools report the correct names. Try the distribution’s CJK fonts, such as `fonts-noto-cjk` on Ubuntu. Reopen Desktop and check the visible names again. Record the original result and the fonts you added.

## Record each result

Copy this table into the release record. Record a pass, failure or untested result for every cell. Note the exact step for each failure or gap. In the release record, include the versions, package details, number of flags checked and any evidence from the disposable profiles. Omit local logs and screenshots from public reports.

| Platform | Package | Upgrade | Fresh install |
| --- | --- | --- | --- |
| Windows x64 | Installer | Untested | Untested |
| macOS on Apple silicon | Disk image | Untested | Untested |
| macOS on Intel | Disk image | Untested | Untested |
| Linux x86-64 | AppImage | Untested | Untested |

Return to the [release checks](release-checklist.md).
