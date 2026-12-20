; NSIS hooks for the 6529 Desktop installer (Tauri bundler, packaging/build-windows.sh).
;
; The web bundle (~14,400 files) is not listed in bundle.resources: the Tauri NSIS
; generator writes one File line per resource and does not escape "$" in source
; paths, and Next.js output has file names such as "$d$reportSlug" and "\$\network.html".
; Instead the whole folder is added with one recursive File /r here, which takes file
; names from the disk without NSIS variable parsing. build-windows.sh sets
; DESKTOP_PACKAGING_WEB_DIR (read at compile time) to the web bundle.
;
; Path length: Windows' classic limit is 260 characters (MAX_PATH), and neither
; Node, Next.js nor the installer can rely on long-path support (it needs a
; machine-wide setting). The installer therefore refuses an install folder that
; would put any installed file past DESKTOP_MAX_PATH (240) characters.
; build-windows.sh sets DESKTOP_PACKAGING_MAX_REL_PATH to the longest path
; inside the install folder (web bundle included), measured at build time.
; - Directory page: .onVerifyInstDir disables Next for a folder that is too
;   long, and the page text says why and gives the limit.
; - Every mode (also silent /S /D=...): the first install step checks again and
;   stops with a message (exit code 2) before anything is copied.

; Signed uninstaller (docs/release-checklist.md, section 3). makensis builds
; uninstall.exe while it compiles the installer and stores it inside; the
; installer only writes it out. !uninstfinalize runs one fixed command on that
; uninstaller before it is stored (packaging/windows/uninstaller-finalize.ps1):
; - capture (build-windows.sh --signing-inputs): copy it out, so it goes to
;   the signing run with the app's programs;
; - swap (build-windows.sh --from-signed): check it is byte for byte the one
;   that was signed, and put the signed copy in its place.
; Any other value (dev builds, plain tauri builds) leaves it unsigned. The
; command's exit code must be 0, or makensis stops.
!if "$%DESKTOP_UNINSTALLER_MODE%" == "capture"
  !uninstfinalize 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$%DESKTOP_UNINSTALLER_SCRIPT%" capture "%1"' = 0
!else if "$%DESKTOP_UNINSTALLER_MODE%" == "swap"
  !uninstfinalize 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$%DESKTOP_UNINSTALLER_SCRIPT%" swap "%1"' = 0
!endif

!define DESKTOP_MAX_PATH 240
!define DESKTOP_MAX_REL_PATH "$%DESKTOP_PACKAGING_MAX_REL_PATH%"
; INSTDIR + "\" + longest relative path <= DESKTOP_MAX_PATH. A non-numeric value
; (the variable not set) fails the build here.
!define /math DESKTOP_MAX_INSTDIR_ ${DESKTOP_MAX_PATH} - ${DESKTOP_MAX_REL_PATH}
!define /math DESKTOP_MAX_INSTDIR ${DESKTOP_MAX_INSTDIR_} - 1
!define DESKTOP_PATH_TOO_LONG "The install folder path is too long. 6529 Desktop installs files up to ${DESKTOP_MAX_REL_PATH} characters deep inside it, and Windows paths must stay within ${DESKTOP_MAX_PATH} characters. Choose a folder whose full path has at most ${DESKTOP_MAX_INSTDIR} characters."

!define MUI_DIRECTORYPAGE_TEXT_TOP "Setup will install 6529 Desktop in the following folder. To install in a different folder, click Browse and select another folder.$\r$\n$\r$\nThe folder's full path may have at most ${DESKTOP_MAX_INSTDIR} characters (Windows path length limit); Next stays disabled for a longer one."

; Called by the directory page whenever the folder changes; Abort disables Next.
Function .onVerifyInstDir
  Push $0
  StrLen $0 $INSTDIR
  IntCmp $0 ${DESKTOP_MAX_INSTDIR} desktop_dir_ok desktop_dir_ok
  Pop $0
  Abort
  desktop_dir_ok:
  Pop $0
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  Push $0
  StrLen $0 $INSTDIR
  IntCmp $0 ${DESKTOP_MAX_INSTDIR} desktop_len_ok desktop_len_ok
    DetailPrint "${DESKTOP_PATH_TOO_LONG}"
    ; Silent installs: also print it to the calling console, as the bundler's
    ; own silent errors do.
    IfSilent 0 desktop_len_ui
      System::Call 'kernel32::AttachConsole(i -1)i.r0'
      IntCmp $0 0 desktop_len_ui
      System::Call 'kernel32::GetStdHandle(i -11)i.r0'
      FileWrite $0 "${DESKTOP_PATH_TOO_LONG}$\r$\n"
    desktop_len_ui:
    MessageBox MB_ICONSTOP|MB_OK "${DESKTOP_PATH_TOO_LONG}$\r$\n$\r$\n$INSTDIR" /SD IDOK
    ; Nothing was copied; remove the (empty) folder the installer just created.
    SetOutPath "$TEMP"
    RMDir "$INSTDIR"
    SetErrorLevel 2
    Quit
  desktop_len_ok:
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; A clean copy: no files from an earlier web bundle survive an upgrade.
  RMDir /r "$INSTDIR\web"
  SetOutPath "$INSTDIR\web"
  ; route-cache is written by the Next server at run time (incremental cache
  ; under renderer\out\server); a bundle that was run in place must not ship it.
  File /r /x route-cache "$%DESKTOP_PACKAGING_WEB_DIR%\*"
  SetOutPath "$INSTDIR"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  RMDir /r "$INSTDIR\web"
  RMDir "$INSTDIR"
  ; The automatic update's downloaded installers (the update and the way
  ; back, up to ~170 MB; src/updates/auto/run.rs): not user data, so they go
  ; with the app even when its data is kept. Not when updating.
  ${If} $UpdateMode <> 1
    SetShellVarContext current
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}\update"
  ${EndIf}
!macroend
