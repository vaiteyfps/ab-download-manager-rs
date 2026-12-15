; Uninstall cleanup: remove the browser native-messaging registrations and the
; "start with Windows" entry and abdm:// handler the app created, but only registrations that point at
; this app's own manifests (never another program's).

!macro ABDM_REMOVE_HOST KEY FILE
  ReadRegStr $R0 HKCU "${KEY}" ""
  StrCmp $R0 "${FILE}" 0 +2
    DeleteRegKey HKCU "${KEY}"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  SetShellVarContext current
  StrCpy $R1 "$APPDATA\dev.abdm-rs.app\native-messaging\chrome.json"
  StrCpy $R2 "$APPDATA\dev.abdm-rs.app\native-messaging\firefox.json"
  !insertmacro ABDM_REMOVE_HOST "Software\Google\Chrome\NativeMessagingHosts\com.abdownloadmanager" "$R1"
  !insertmacro ABDM_REMOVE_HOST "Software\Chromium\NativeMessagingHosts\com.abdownloadmanager" "$R1"
  !insertmacro ABDM_REMOVE_HOST "Software\Microsoft\Edge\NativeMessagingHosts\com.abdownloadmanager" "$R1"
  !insertmacro ABDM_REMOVE_HOST "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.abdownloadmanager" "$R1"
  !insertmacro ABDM_REMOVE_HOST "Software\Mozilla\NativeMessagingHosts\com.abdownloadmanager" "$R2"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "AB Download Manager RS"
  ; abdm:// links, only when they still start this copy of the app
  ReadRegStr $R0 HKCU "Software\Classes\abdm\shell\open\command" ""
  StrCmp $R0 '"$INSTDIR\abdm-app.exe" "%1"' 0 +2
    DeleteRegKey HKCU "Software\Classes\abdm"
  ; magnet: links and the .torrent "Open with" entry, only when they start this copy of the app
  ReadRegStr $R0 HKCU "Software\Classes\magnet\shell\open\command" ""
  StrCmp $R0 '"$INSTDIR\abdm-app.exe" "%1"' 0 +2
    DeleteRegKey HKCU "Software\Classes\magnet"
  ReadRegStr $R0 HKCU "Software\Classes\ABDMRS.torrent\shell\open\command" ""
  StrCmp $R0 '"$INSTDIR\abdm-app.exe" "%1"' 0 +3
    DeleteRegKey HKCU "Software\Classes\ABDMRS.torrent"
    DeleteRegValue HKCU "Software\Classes\.torrent\OpenWithProgids" "ABDMRS.torrent"
!macroend
