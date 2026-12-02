; SPDX-License-Identifier: GPL-3.0-or-later

; Windows installer hooks.
;
; tauri-bundler v2 expands `NSIS_HOOK_PREINSTALL`, `NSIS_HOOK_POSTINSTALL`, and
; `NSIS_HOOK_PREUNINSTALL`. The `customInstall` / `customUnInstall` names this
; file used to carry are never expanded, so none of it ran.
;
; Install directory: tauri-bundler remembers it under
; `HKCU\Software\<manufacturer>\<productName>`, with `manufacturer` taken from
; `bundle.publisher` (else the second identifier segment). Moving the publisher
; between releases moved that key, so 0.4.2 could not find the 0.4.1 directory
; and installed beside it in `%LOCALAPPDATA%` instead of over it. An in-app
; update is launched by the *old* binary, so only the new installer can recover
; the previous directory: it falls back to the legacy keys below when the
; directory it resolved has no `ice-box.exe`.
; `scripts/check-nsis-install-identity.sh` keeps the identity from moving again
; and `scripts/verify-nsis-in-place-update.sh` replays this upgrade in CI.

!include LogicLib.nsh

; Directory the template's `SetOutPath $INSTDIR` created before the preinstall
; hook adopted another one; emptied by the postinstall hook.
Var IceBoxDefaultDir

; Main executable name. This file is included before the template defines
; `MAINBINARYNAME`, so functions compiled here cannot use it; the macros below
; expand after the definition and copy it here.
Var IceBoxMainBinary

!macro NSIS_HOOK_PREINSTALL
  StrCpy $IceBoxMainBinary "${MAINBINARYNAME}.exe"
  ; Any unattended install is a replacement: `/P` is what the in-app updater
  ; passes, `/S` is a scripted install, `/UPDATE` is the template's own flag.
  ; A GUI install keeps the directory the user picked on the directory page.
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
  ${AndIfNot} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ; The template ran `SetOutPath $INSTDIR` before this hook, which created the
    ; default directory; remember it so the postinstall hook can drop it.
    StrCpy $IceBoxDefaultDir $INSTDIR
    Call IceBoxAdoptPreviousInstallDir
    ; `File` writes to `$OUTDIR`, not `$INSTDIR`.
    SetOutPath "$INSTDIR"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCpy $IceBoxMainBinary "${MAINBINARYNAME}.exe"
  ; `/UPDATE` skips shortcut creation, so a shortcut left over from an older
  ; layout keeps launching the old copy.
  Push "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  Call IceBoxRepairShortcut
  Push "$DESKTOP\${PRODUCTNAME}.lnk"
  Call IceBoxRepairShortcut
  ; A copy this install supersedes bakes its own `$INSTDIR` into its
  ; uninstaller, and running it deletes this installation's shared
  ; `Uninstall\ice-box` key. Drop those uninstallers: the leftovers are inert.
  ; Only registry-recorded locations: never a hard-coded path, which could be
  ; another live install.
  Push "Software\yilong-musk\ice-box"
  Call IceBoxDropStaleRegCopy
  Push "Software\supreulu\ice-box"
  Call IceBoxDropStaleRegCopy
  ; The default directory `SetOutPath` created before adopting another one.
  Push "$IceBoxDefaultDir"
  Call IceBoxDropAbandonedDir
!macroend

; Adopt the directory an older publisher key recorded, when `$INSTDIR` has no
; binary yet. The running app launched this installer, so a directory without
; `ice-box.exe` is never where it came from.
Function IceBoxAdoptPreviousInstallDir
  Push $R0

  ReadRegStr $R0 HKCU "Software\yilong-musk\ice-box" ""
  ${If} $R0 != ""
  ${AndIf} ${FileExists} "$R0\$IceBoxMainBinary"
    Goto icebox_adopt
  ${EndIf}

  ReadRegStr $R0 HKCU "Software\supreulu\ice-box" ""
  ${If} $R0 != ""
  ${AndIf} ${FileExists} "$R0\$IceBoxMainBinary"
    Goto icebox_adopt
  ${EndIf}

  Goto icebox_done

  icebox_adopt:
    StrCpy $INSTDIR "$R0"
    DetailPrint "Updating the existing installation at $INSTDIR"
  icebox_done:
  Pop $R0
FunctionEnd

; Repoint an existing shortcut at this installation. A missing shortcut is left
; missing: an update must not resurrect one the user deleted.
Function IceBoxRepairShortcut
  Exch $R0
  Push $R1
  Push $R2
  Push $0
  Push $1
  Push $2
  Push $3
  StrCpy $R1 "$INSTDIR\$IceBoxMainBinary"
  ${If} ${FileExists} "$R0"
    !insertmacro IsShortcutTarget "$R0" "$R1"
    Pop $R2
    ${If} $R2 = 0
      !insertmacro SetShortcutTarget "$R0" "$R1"
      DetailPrint "Repointed shortcut $R0 to $R1"
    ${EndIf}
  ${EndIf}
  Pop $3
  Pop $2
  Pop $1
  Pop $0
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd

; Resolve a previous publisher's install directory, then drop its uninstaller.
Function IceBoxDropStaleRegCopy
  Exch $R0
  Push $R1
  ReadRegStr $R1 HKCU "$R0" ""
  Push $R1
  Call IceBoxDropStaleUninstaller
  Pop $R1
  Pop $R0
FunctionEnd

; Remove the uninstaller of a superseded copy, so it cannot delete this
; installation's shared registry entry.
Function IceBoxDropStaleUninstaller
  Exch $R0
  ${If} $R0 != ""
  ${AndIf} $R0 != $INSTDIR
  ${AndIf} ${FileExists} "$R0\uninstall.exe"
    DetailPrint "Removing the superseded uninstaller at $R0"
    Delete "$R0\uninstall.exe"
  ${EndIf}
  Pop $R0
FunctionEnd

; Remove a directory `SetOutPath` created before the hook adopted another one.
; `RMDir` only succeeds on an empty directory, so a real install is never
; touched.
Function IceBoxDropAbandonedDir
  Exch $R0
  ${If} $R0 != ""
  ${AndIf} $R0 != $INSTDIR
    RMDir "$R0"
  ${EndIf}
  Pop $R0
FunctionEnd

!macro NSIS_HOOK_PREUNINSTALL
  ; Login item: the app writes a per-user Run value when "Launch at login" is
  ; on (crates/ice-runtime/src/autostart.rs). An upgrade re-registers it on
  ; the next launch from settings.json, so deleting it here is safe — leaving
  ; it pointing at a removed executable is not.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "ice-box"
  ; Best-effort: delete the task from an unelevated uninstaller.
  nsExec::ExecToLog 'schtasks /Delete /TN ice-box-tun /F'
  ; Protected Program Files copies and ProgramData run dir are admin-owned.
  ; Request elevation so the leftover tree is removed (the user can cancel;
  ; leftovers are inert once the task is gone). Fall back to the pre-ProgramFiles
  ; launcher path so an upgrade-then-uninstall still wipes %ProgramData%\ice-box.
  IfFileExists "$PROGRAMFILES\ice-box\ice-tun-launcher.exe" 0 try_legacy_protected_cleanup
    ExecShellWait "runas" "$PROGRAMFILES\ice-box\ice-tun-launcher.exe" "--delete-task" SW_HIDE
    Goto skip_protected_cleanup
  try_legacy_protected_cleanup:
  ReadEnvStr $0 PROGRAMDATA
  IfFileExists "$0\ice-box\bin\ice-tun-launcher.exe" 0 skip_protected_cleanup
    ExecShellWait "runas" "$0\ice-box\bin\ice-tun-launcher.exe" "--delete-task" SW_HIDE
  skip_protected_cleanup:
!macroend
