; What the app registers with Windows and the browsers while it runs goes when the app is uninstalled: but only what still leads
; to this version, and never what belongs to the Rust version or to another program.

!macro ABDM_REMOVE_HOST KEY FILE
  ReadRegStr $R0 HKCU "${KEY}" ""
  StrCmp $R0 "${FILE}" 0 +2
    DeleteRegKey HKCU "${KEY}"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; An update keeps everything
  ${If} $UpdateMode <> 1
    SetShellVarContext current
    StrCpy $R1 "$APPDATA\${BUNDLEID}\native-messaging\chrome.json"
    StrCpy $R2 "$APPDATA\${BUNDLEID}\native-messaging\firefox.json"
    !insertmacro ABDM_REMOVE_HOST "Software\Google\Chrome\NativeMessagingHosts\com.abdownloadmanager" "$R1"
    !insertmacro ABDM_REMOVE_HOST "Software\Chromium\NativeMessagingHosts\com.abdownloadmanager" "$R1"
    !insertmacro ABDM_REMOVE_HOST "Software\Microsoft\Edge\NativeMessagingHosts\com.abdownloadmanager" "$R1"
    !insertmacro ABDM_REMOVE_HOST "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.abdownloadmanager" "$R1"
    !insertmacro ABDM_REMOVE_HOST "Software\Mozilla\NativeMessagingHosts\com.abdownloadmanager" "$R2"
    ; abdm:// links, only if they still start this copy of the app
    ReadRegStr $R0 HKCU "Software\Classes\abdm\shell\open\command" ""
    StrCmp $R0 '"$INSTDIR\${MAINBINARYNAME}.exe" "%1"' 0 +2
      DeleteRegKey HKCU "Software\Classes\abdm"
  ${EndIf}
!macroend
