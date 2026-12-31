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

; Until 0.12.1, the app had another name, and so another folder. When the new one is in place, the old one uninstalls itself (it
; keeps the user's data, which both use), and its shortcuts are made anew. Otherwise there would be two of it.
!macro REMOVE_OLD_NAME
  ReadRegStr $R3 HKCU "Software\${MANUFACTURER}\${OLDPRODUCTNAME}" ""
  ${If} $R3 != ""
    StrCpy $R4 0
    StrCpy $R5 0
    ${If} ${FileExists} "$SMPROGRAMS\${OLDPRODUCTNAME}.lnk"
      StrCpy $R4 1
    ${EndIf}
    ${If} ${FileExists} "$DESKTOP\${OLDPRODUCTNAME}.lnk"
      StrCpy $R5 1
    ${EndIf}
    ${If} $R3 == $INSTDIR
      ; The new one was put into the same folder, and has replaced the uninstaller
      !insertmacro CheckIfAppIsRunning "$INSTDIR\${OLDBINARYNAME}.exe" "${OLDPRODUCTNAME}"
      Delete "$INSTDIR\${OLDBINARYNAME}.exe"
      Delete "$SMPROGRAMS\${OLDPRODUCTNAME}.lnk"
      Delete "$DESKTOP\${OLDPRODUCTNAME}.lnk"
      DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OLDPRODUCTNAME}"
      DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${OLDPRODUCTNAME}"
    ${ElseIf} ${FileExists} "$R3\uninstall.exe"
      ; With _? it runs where it is, so that this can wait for its end, but it cannot delete itself
      ExecWait '"$R3\uninstall.exe" /S _?=$R3'
      Delete "$R3\uninstall.exe"
      RMDir "$R3"
    ${EndIf}
    ${If} $R4 = 1
    ${AndIfNot} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
      !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${EndIf}
    ${If} $R5 = 1
    ${AndIfNot} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
      CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
      !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
    DeleteRegKey HKCU "Software\${MANUFACTURER}\${OLDPRODUCTNAME}"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro REMOVE_OLD_NAME
!macroend
