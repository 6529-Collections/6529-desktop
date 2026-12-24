import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

// Read the installer source only. The Windows package smoke test covers normal
// bundle and update-cache cleanup with a disposable installation.
const hooks = readFileSync(new URL("./installer-hooks.nsh", import.meta.url), "utf8")
  .replaceAll("\r\n", "\n");

function macro(name) {
  const start = hooks.indexOf("!macro " + name);
  assert.ok(start >= 0, name);
  const end = hooks.indexOf("!macroend", start);
  assert.ok(end > start, name);
  return hooks.slice(start, end);
}

function inOrder(body, ...steps) {
  let offset = 0;
  for (const step of steps) {
    const found = body.indexOf(step, offset);
    assert.ok(found >= 0, step);
    offset = found + step.length;
  }
}

test("install and uninstall use the same checked walker for the web bundle", () => {
  assert.doesNotMatch(hooks, /^\s*RMDir\s+\/r\b/im);
  inOrder(macro("NSIS_HOOK_POSTINSTALL"),
    '!insertmacro DesktopClean "" "$INSTDIR" "web" ""',
    "IfErrors 0 desktop_web_ready", "SetErrorLevel 2", "Quit",
    "desktop_web_ready:", 'SetOutPath "$INSTDIR\\web"', "File /r /x route-cache");
  inOrder(macro("NSIS_HOOK_POSTUNINSTALL"),
    '!insertmacro DesktopClean "un." "$INSTDIR" "web" ""',
    "${If} ${Errors}", "${Else}", 'RMDir "$INSTDIR"');
});

test("update mode leaves downloads in place and normal uninstall checks both components", () => {
  const uninstall = macro("NSIS_HOOK_POSTUNINSTALL");
  const current = uninstall.slice(uninstall.indexOf("${If} $UpdateMode <> 1"));
  inOrder(current.slice(0, current.indexOf("${EndIf}")),
    "${If} $UpdateMode <> 1", "SetShellVarContext current",
    '!insertmacro DesktopClean "un." "$LOCALAPPDATA" "${BUNDLEID}" "update"');
});

test("parents and nested entries pass the same reparse and directory checks", () => {
  const walker = macro("DesktopTreeFunctions");
  inOrder(walker, "GetFileAttributesW", "StrCmp $5 -1 clean_missing",
    "IntOp $6 $5 & 0x400", "StrCmp $6 0 0 clean_done",
    "CreateFileW", "0x02200000", "GetFileAttributesW", "IntOp $6 $5 & 0x410",
    "StrCmp $6 16 0 clean_close", 'StrCpy $0 "$0\\$1"',
    "Call ${prefix}DesktopCleanTree", "FindFirst", 'StrCmp $6 "." clean_next',
    'StrCmp $6 ".." clean_next', 'StrCpy $0 "$0\\$6"',
    "Call ${prefix}DesktopCleanTree", "StrCmp $4 1 clean_next",
    "FindClose", "Goto clean_close", "clean_empty:", "RemoveDirectoryW");
  inOrder(walker, "clean_file:", "StrCmp $3 1 0 clean_done", "DeleteFileW");
});

test("missing cache or first install succeeds while other attribute errors stop cleanup", () => {
  inOrder(macro("DesktopTreeFunctions"),
    "StrCpy $4 0", "clean_missing:", "StrCmp $6 2 clean_absent",
    "StrCmp $6 3 0 clean_done", "clean_absent:", "StrCpy $4 1", "clean_done:");
});
