; SPDX-License-Identifier: AGPL-3.0-only

; Versions up to 1.x were installed by electron-builder under this ID. Their
; uninstaller keeps the settings, and with --updated also the vdsd service.
!define ELECTRON_APP "Software\Microsoft\Windows\CurrentVersion\Uninstall\40464839-1bb3-5f24-b04b-13b55106e88b"
!define ELECTRON_PLACE "Software\40464839-1bb3-5f24-b04b-13b55106e88b"

!macro NSIS_HOOK_PREINSTALL
  Push $R0
  Push $R1
  Push $R2
  ReadRegStr $R0 HKCU "${ELECTRON_APP}" "UninstallString"
  ReadRegStr $R1 HKCU "${ELECTRON_PLACE}" "InstallLocation"
  ${If} $R0 != ""
  ${AndIf} ${FileExists} "$R1\Uninstall OpenDS5.exe"
    DetailPrint "Removing the older version..."
    ; It gives up while a program runs from its folder, itself included. With
    ; _?= it does not copy itself away, so that this waits for it.
    InitPluginsDir
    CopyFiles /SILENT "$R1\Uninstall OpenDS5.exe" "$PLUGINSDIR\old-uninstaller.exe"
    ; Files can still be in use for a moment after the app has closed.
    StrCpy $R2 0
    ${Do}
      ClearErrors
      ExecWait '"$PLUGINSDIR\old-uninstaller.exe" /S /KEEP_APP_DATA /currentuser --updated _?=$R1' $R0
      ${If} ${Errors}
        StrCpy $R0 1
      ${EndIf}
      IntOp $R2 $R2 + 1
      ${If} $R0 = 0
      ${OrIf} $R2 >= 5
        ${ExitDo}
      ${EndIf}
      Sleep 1000
    ${Loop}
    DetailPrint "The older version's uninstaller ended with $R0."
  ${EndIf}
  Pop $R2
  Pop $R1
  Pop $R0
!macroend

; The updater of versions up to 1.x asks for a restart in its own way.
!macro NSIS_HOOK_POSTINSTALL
  Push $R0
  Push $R1
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "--force-run" $R1
  ${IfNot} ${Errors}
    Exec '"$INSTDIR\${MAINBINARYNAME}.exe"'
  ${EndIf}
  Pop $R1
  Pop $R0
!macroend

; Uninstalling also removes the vdsd service, like Settings > Uninstall in the
; app. The script asks for administrator rights itself. USB/IP and HidHide
; stay: other programs use them too.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIf} ${FileExists} "$INSTDIR\installer\windows\opends5-setup.ps1"
    DetailPrint "Removing the vdsd service..."
    ExecWait '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "$INSTDIR\installer\windows\opends5-setup.ps1" -Uninstall -Yes'
  ${EndIf}
!macroend
