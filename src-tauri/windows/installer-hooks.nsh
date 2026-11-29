; Sonora installer hooks. Association registration/cleanup reuses the app's own code path
; (src-tauri/src/commands/integration.rs) so the installer and the portable in-app buttons
; behave identically and there is exactly one cleanup implementation.
!macro NSIS_HOOK_POSTINSTALL
  ; Register audio + video for the installed exe (per-user HKCU, no UserChoice writes).
  ExecWait '"$INSTDIR\Sonora.exe" --register-associations'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Runs before file removal, so the exe is still present: full sweep including FileExts,
  ; MuiCache and stale defaults — same purge the uninstaller-independent cleanup uses.
  ExecWait '"$INSTDIR\Sonora.exe" --purge-associations'
!macroend
