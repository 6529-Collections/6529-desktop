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

; Both NSIS programs need their own copy. $0 is the current path, $1 and $2
; are fixed child names still to follow, $3 allows leaf files inside the tree,
; and $4 reports success. Keep each parent open during descent. Never pass a
; checked path to another recursive walker.
!macro DesktopTreeFunctions prefix
Function ${prefix}DesktopCleanTree
  Push $5
  Push $6
  Push $7
  StrCpy $4 0
  StrLen $5 $0
  ; Leave room for the search suffix and terminator under MAX_PATH.
  IntCmp $5 257 clean_length_ok clean_length_ok clean_done
  clean_length_ok:
  System::Call 'kernel32::GetFileAttributesW(w r0)i.r5 ?e'
  Pop $6
  StrCmp $5 -1 clean_missing
  IntOp $6 $5 & 0x400 ; FILE_ATTRIBUTE_REPARSE_POINT
  StrCmp $6 0 0 clean_done
  IntOp $6 $5 & 0x10 ; FILE_ATTRIBUTE_DIRECTORY
  StrCmp $6 0 clean_file

  ; Open the directory itself, without following a reparse point. Deny
  ; write and delete sharing while it is a parent, then check it again.
  System::Call 'kernel32::CreateFileW(w r0, i 128, i 1, p 0, i 3, i 0x02200000, p 0)p.r7'
  StrCmp $7 -1 clean_done
  System::Call 'kernel32::GetFileAttributesW(w r0)i.r5'
  IntOp $6 $5 & 0x410
  StrCmp $6 16 0 clean_close
  StrCmp $1 "" clean_walk
  Push $0
  Push $1
  Push $2
  StrCpy $0 "$0\$1"
  StrCpy $1 "$2"
  StrCpy $2 ""
  Call ${prefix}DesktopCleanTree
  Pop $2
  Pop $1
  Pop $0
  Goto clean_close

  clean_walk:
  ClearErrors
  FindFirst $5 $6 "$0\*"
  IfErrors clean_close
  clean_entry:
  StrCmp $6 "" clean_empty
  StrCmp $6 "." clean_next
  StrCmp $6 ".." clean_next
  Push $0
  Push $3
  StrCpy $0 "$0\$6"
  StrCpy $3 1
  Call ${prefix}DesktopCleanTree
  Pop $3
  Pop $0
  StrCmp $4 1 clean_next
  FindClose $5
  Goto clean_close
  clean_next:
  FindNext $5 $6
  Goto clean_entry

  clean_empty:
  FindClose $5
  System::Call 'kernel32::CloseHandle(p r7)'
  System::Call 'kernel32::RemoveDirectoryW(w r0)i.r4'
  Goto clean_done
  clean_close:
  System::Call 'kernel32::CloseHandle(p r7)'
  Goto clean_done
  clean_file:
  StrCmp $3 1 0 clean_done
  System::Call 'kernel32::DeleteFileW(w r0)i.r4'
  Goto clean_done
  clean_missing:
  ; A missing bundle on first install or an unused update cache is normal.
  StrCmp $6 2 clean_absent
  StrCmp $6 3 0 clean_done
  clean_absent:
  StrCpy $4 1
  clean_done:
  Pop $7
  Pop $6
  Pop $5
FunctionEnd
!macroend

!insertmacro DesktopTreeFunctions ""
!insertmacro DesktopTreeFunctions "un."

!macro DesktopClean prefix base first second
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  StrCpy $0 "${base}"
  StrCpy $1 "${first}"
  StrCpy $2 "${second}"
  StrCpy $3 0
  Call ${prefix}DesktopCleanTree
  ClearErrors
  StrCmp $4 1 +2
  SetErrors
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; A clean copy: no files from an earlier web bundle survive an upgrade.
  !insertmacro DesktopClean "" "$INSTDIR" "web" ""
  IfErrors 0 desktop_web_ready
    DetailPrint "Could not safely replace the 6529 Desktop web folder."
    SetErrorLevel 2
    Quit
  desktop_web_ready:
  SetOutPath "$INSTDIR\web"
  ; route-cache is written by the Next server at run time (incremental cache
  ; under renderer\out\server); a bundle that was run in place must not ship it.
  File /r /x route-cache "$%DESKTOP_PACKAGING_WEB_DIR%\*"
  SetOutPath "$INSTDIR"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro DesktopClean "un." "$INSTDIR" "web" ""
  ${If} ${Errors}
    DetailPrint "Skipped cleanup of the 6529 Desktop web folder."
  ${Else}
    RMDir "$INSTDIR"
  ${EndIf}
  ; The automatic update's downloaded installers (the update and the way
  ; back, up to ~170 MB; src/updates/auto/run.rs): not user data, so they go
  ; with the app even when its data is kept. Not when updating.
  ${If} $UpdateMode <> 1
    SetShellVarContext current
    !insertmacro DesktopClean "un." "$LOCALAPPDATA" "${BUNDLEID}" "update"
    ${If} ${Errors}
      DetailPrint "Skipped cleanup of the 6529 Desktop update folder."
    ${EndIf}
  ${EndIf}
!macroend
