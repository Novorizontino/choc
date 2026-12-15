; Choc installer (NSIS 3, Unicode). Built by scripts/release.ps1:
;
;   makensis /DVERSION=0.2.0 /DEXE=<path to choc-native.exe> /DOUTFILE=<setup.exe> packaging\installer.nsi
;
; Per-user install that takes the place of the Tauri (web) installer, so an update from the web
; version replaces it in place:
; - same folder ($LOCALAPPDATA\Choc, or the folder stored in HKCU\Software\choc\Choc by either
;   installer), same exe name (choc.exe: Start menu shortcut and any autostart entry keep
;   working), same uninstall key (HKCU\...\Uninstall\Choc), same Start menu shortcut.
; - Command line of the updaters (tauri-plugin-updater in passive mode and native/src/updater.rs):
;   /P passive (progress only, no questions), /UPDATE (update: keep the user's shortcuts as they
;   are), /R relaunch Choc at the end, /ARGS <args> passed to the relaunched Choc. /S (silent) and
;   /D=<dir> are NSIS's own.
; - A running Choc (web choc.exe or native choc.exe / choc-native.exe) is asked to quit, then
;   closed, then killed. A killed Choc may leave the Windows taskbar hidden: relaunching Choc
;   fixes that (it re-reads taskbar.json); otherwise the installer runs `choc.exe
;   --restore-taskbar`.
; - The uninstaller quits Choc, gives the taskbar back (`--restore-taskbar`), then deletes the
;   files, the shortcut and the registry keys. Settings in %APPDATA%\dev.choc.bar are kept unless the user asks.
;
; Notifications need the sparse package in this folder (package identity, see AppxManifest.xml).
; With /DMSIX=<choc.msix> /DCER=<ChocDev.cer> (scripts\release.ps1 passes both) the installer
; copies them with register-package.ps1 and registers the package. Its self-signed certificate must
; be trusted machine-wide: an interactive install explains it and asks (one UAC prompt per
; certificate); updates and silent installs never prompt, they only register when the certificate
; is already trusted. The uninstaller removes the registration (the certificate stays trusted).

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma

!ifndef VERSION
  !error "Pass /DVERSION=<x.y.z>"
!endif
!ifndef EXE
  !error "Pass /DEXE=<path to choc-native.exe>"
!endif
!ifndef OUTFILE
  !define OUTFILE "Choc_${VERSION}_x64-setup.exe"
!endif
!ifndef VIVERSION
  !define VIVERSION "${VERSION}.0"
!endif

!define PRODUCTNAME "Choc"
; Name shown to the user. PRODUCTNAME stays "Choc": it names the install folder and registry keys.
!define DISPLAYNAME "ChocBar"
; The Tauri bundler derived the manufacturer from the identifier dev.choc.bar.
!define MANUFACTURER "choc"
!define MAINEXE "choc.exe"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUKEY "Software\${MANUFACTURER}\${PRODUCTNAME}"
; Native Choc quits when this event is set (native/src/main.rs QUIT_EVENT).
!define QUIT_EVENT "Local\ChocNativeQuit"
; Left by the web version: WebView2's profile (EBWebView). Settings are in %APPDATA%, not here.
!define WEBVIEW_DATA "$LOCALAPPDATA\dev.choc.bar"

!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh

Name "${DISPLAYNAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${PRODUCTNAME}"
InstallDirRegKey HKCU "${MANUKEY}" ""
RequestExecutionLevel user
BrandingText "${DISPLAYNAME} ${VERSION}"

VIProductVersion "${VIVERSION}"
VIAddVersionKey /LANG=0 "ProductName" "${DISPLAYNAME}"
VIAddVersionKey /LANG=0 "FileDescription" "${DISPLAYNAME} ${VERSION} Setup"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "CompanyName" "${MANUFACTURER}"
VIAddVersionKey /LANG=0 "LegalCopyright" "MIT"

Var Passive   ; /P
Var Update    ; /UPDATE
Var Relaunch  ; /R
Var AppArgs   ; /ARGS ...
Var Killed    ; Choc had to be closed from outside (its taskbar restore may not have run)
Var Session   ; this session's id (only this user's Choc is closed)

!define MUI_ICON "icons\icon.ico"
!define MUI_UNICON "icons\icon.ico"
!define MUI_ABORTWARNING

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE FinishLeave
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunChoc
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "PortugueseBR"

LangString CloseFailed ${LANG_ENGLISH} "ChocBar is still running and could not be closed. Close it and try again."
LangString CloseFailed ${LANG_PORTUGUESEBR} "O ChocBar ainda está aberto e não pôde ser fechado. Feche-o e tente de novo."
LangString Closing ${LANG_ENGLISH} "Closing ChocBar..."
LangString Closing ${LANG_PORTUGUESEBR} "Fechando o ChocBar..."

; Asked when the uninstaller opens (not with /S). Yes keeps Choc.
LangString OneMoreChance ${LANG_ENGLISH} "Are you sure? Without ChocBar you go back to the same old stuttering Windows and leave all this comfort behind.$\r$\n$\r$\nWon't you give us one more chance?$\r$\n$\r$\nYes: keep ChocBar    No: uninstall"
LangString OneMoreChance ${LANG_PORTUGUESEBR} "Tem certeza? Sem o ChocBar você volta para o trava-trava de sempre do Windows e deixa todo esse conforto para trás.$\r$\n$\r$\nNão quer nos dar mais uma chance?$\r$\n$\r$\nSim: ficar com o ChocBar    Não: desinstalar"
LangString DeleteSettings ${LANG_ENGLISH} "Also delete your ChocBar settings and pinned apps?"
LangString DeleteSettings ${LANG_PORTUGUESEBR} "Apagar também suas configurações e apps fixados do ChocBar?"

; --- Closing a running Choc (installer and uninstaller) ----------------------------------------

!macro CHOC_PROCESS_FUNCS un
  ; Pushes 1 when choc.exe or choc-native.exe runs in this session, else 0.
  Function ${un}ChocRunning
    Push $0
    Push $1
    StrCpy $1 0
    nsExec::ExecToStack `"$SYSDIR\tasklist.exe" /NH /FO CSV /FI "IMAGENAME eq ${MAINEXE}" /FI "SESSION eq $Session"`
    Pop $0
    Pop $0
    StrCpy $0 $0 1
    ${If} $0 == '"'
      StrCpy $1 1
    ${EndIf}
    nsExec::ExecToStack `"$SYSDIR\tasklist.exe" /NH /FO CSV /FI "IMAGENAME eq choc-native.exe" /FI "SESSION eq $Session"`
    Pop $0
    Pop $0
    StrCpy $0 $0 1
    ${If} $0 == '"'
      StrCpy $1 1
    ${EndIf}
    StrCpy $0 $1
    Pop $1
    Exch $0
  FunctionEnd

  ; Waits up to N x 100 ms (on the stack) for Choc to exit. Pushes 1 when it is gone.
  Function ${un}ChocWaitGone
    Exch $0
    Push $1
    ${Do}
      Call ${un}ChocRunning
      Pop $1
      ${If} $1 == 0
        StrCpy $0 1
        ${Break}
      ${EndIf}
      ${If} $0 <= 0
        StrCpy $0 0
        ${Break}
      ${EndIf}
      Sleep 100
      IntOp $0 $0 - 1
    ${Loop}
    Pop $1
    Exch $0
  FunctionEnd

  ; 1) native Choc: set its quit event (it gives the shell back and exits); the web Choc may
  ;    still be exiting after starting this installer; 2) WM_CLOSE (taskkill); 3) taskkill /F.
  Function ${un}CloseChoc
    Push $0
    System::Call 'kernel32::GetCurrentProcessId() i .r0'
    System::Call 'kernel32::ProcessIdToSessionId(i r0, *i .r0) i'
    StrCpy $Session $0
    Call ${un}ChocRunning
    Pop $0
    ${If} $0 == 1
      DetailPrint "$(Closing)"
      System::Call 'kernel32::OpenEventW(i 0x0002, i 0, w "${QUIT_EVENT}") p .r0'
      ${If} $0 P<> 0
        System::Call 'kernel32::SetEvent(p r0)'
        System::Call 'kernel32::CloseHandle(p r0)'
      ${EndIf}
      Push 80
      Call ${un}ChocWaitGone
      Pop $0
      ${If} $0 == 0
        StrCpy $Killed 1
        nsExec::Exec `"$SYSDIR\taskkill.exe" /IM ${MAINEXE} /FI "SESSION eq $Session"`
        Pop $0
        nsExec::Exec `"$SYSDIR\taskkill.exe" /IM choc-native.exe /FI "SESSION eq $Session"`
        Pop $0
        Push 30
        Call ${un}ChocWaitGone
        Pop $0
      ${EndIf}
      ${If} $0 == 0
        nsExec::Exec `"$SYSDIR\taskkill.exe" /F /IM ${MAINEXE} /FI "SESSION eq $Session"`
        Pop $0
        nsExec::Exec `"$SYSDIR\taskkill.exe" /F /IM choc-native.exe /FI "SESSION eq $Session"`
        Pop $0
        Push 50
        Call ${un}ChocWaitGone
        Pop $0
      ${EndIf}
      ${If} $0 == 0
        IfSilent +2
        MessageBox MB_ICONSTOP|MB_OK "$(CloseFailed)"
        Pop $0
        SetErrorLevel 2
        Abort
      ${EndIf}
    ${EndIf}
    Pop $0
  FunctionEnd
!macroend
!insertmacro CHOC_PROCESS_FUNCS ""
!insertmacro CHOC_PROCESS_FUNCS "un."

; --- Installer -----------------------------------------------------------------------------------

Function .onInit
  StrCpy $Passive 0
  StrCpy $Update 0
  StrCpy $Relaunch 0
  StrCpy $AppArgs ""
  StrCpy $Killed 0
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/P" $R1
  ${IfNot} ${Errors}
    StrCpy $Passive 1
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/UPDATE" $R1
  ${IfNot} ${Errors}
    StrCpy $Update 1
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/R" $R1
  ${IfNot} ${Errors}
    StrCpy $Relaunch 1
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/ARGS" $R1
  ${IfNot} ${Errors}
    StrCpy $AppArgs $R1
  ${EndIf}
  ClearErrors
  ${If} $Passive == 1
    SetAutoClose true
  ${EndIf}
FunctionEnd

Function SkipIfPassive
  ${If} $Passive == 1
    Abort
  ${EndIf}
  ; The updater relaunches Choc itself: no "Run Choc" question.
  ${If} $Relaunch == 1
    Abort
  ${EndIf}
FunctionEnd

Function RunChoc
  Exec '"$INSTDIR\${MAINEXE}" $AppArgs'
FunctionEnd

Function RestoreTaskbar
  ${If} $Killed == 1
    ExecWait '"$INSTDIR\${MAINEXE}" --restore-taskbar'
  ${EndIf}
FunctionEnd

; Interactive finish page: "Run Choc" unchecked after Choc was killed -> give the taskbar back.
Function FinishLeave
  ${NSD_GetState} $mui.FinishPage.Run $0
  ${If} $0 <> ${BST_CHECKED}
    Call RestoreTaskbar
  ${EndIf}
FunctionEnd

Function .onInstSuccess
  ${If} $Relaunch == 1
    Call RunChoc
  ${ElseIf} $Passive == 1
    Call RestoreTaskbar
  ${ElseIf} ${Silent}
    Call RestoreTaskbar
  ${EndIf}
FunctionEnd

!ifdef MSIX
!define REGPKG `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\register-package.ps1"`

; Registers the sparse package (notifications). Never fails the install: without it Choc works,
; only the notification center says the package is not registered.
Function RegisterPackage
  DetailPrint "Registrando o pacote de notificações"
  ${If} $Passive == 1
  ${OrIf} ${Silent}
    nsExec::Exec `${REGPKG} -NoPrompt`
    Pop $0
    Return
  ${EndIf}
  nsExec::Exec `${REGPKG} -CheckOnly`
  Pop $0
  ${If} $0 == 2
    MessageBox MB_YESNO|MB_ICONINFORMATION "Para mostrar as notificações do Windows na central do ChocBar, o Windows precisa confiar no certificado do ChocBar.$\r$\n$\r$\nIsso pede permissão de administrador uma vez. Dá para fazer depois pelas configurações do ChocBar.$\r$\n$\r$\nConfiar agora?" IDYES +2
    Return
  ${EndIf}
  nsExec::Exec `${REGPKG}`
  Pop $0
  ${If} $0 != 0
    DetailPrint "Pacote de notificações não registrado (código $0)"
  ${EndIf}
FunctionEnd
!endif

Section "Install"
  Call CloseChoc
  SetOutPath "$INSTDIR"
  File "/oname=${MAINEXE}" "${EXE}"

  ; Leftovers of the web (Tauri) version.
  Delete "$INSTDIR\WebView2Loader.dll"
  RMDir /r "$INSTDIR\resources"
  RMDir /r "${WEBVIEW_DATA}\EBWebView"
  RMDir "${WEBVIEW_DATA}"

!ifdef MSIX
  File "/oname=choc.msix" "${MSIX}"
  File "/oname=ChocDev.cer" "${CER}"
  File "register-package.ps1"
  Call RegisterPackage
!endif

  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${MANUKEY}" "" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${DISPLAYNAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" '"$INSTDIR\${MAINEXE}"'
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegStr HKCU "${UNINSTKEY}" "MainBinaryName" "${MAINEXE}"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" "$0"

  ; An update keeps the shortcuts as the user left them (the target path does not change).
  ${If} $Update == 0
    CreateShortcut "$SMPROGRAMS\${DISPLAYNAME}.lnk" "$INSTDIR\${MAINEXE}"
  ${EndIf}
  ; Renamed from Choc to ChocBar: replace the old Start menu shortcut.
  ${If} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    CreateShortcut "$SMPROGRAMS\${DISPLAYNAME}.lnk" "$INSTDIR\${MAINEXE}"
  ${EndIf}
SectionEnd

; --- Uninstaller ---------------------------------------------------------------------------------

Function un.onInit
  StrCpy $Killed 0
  !insertmacro MUI_UNGETLANGUAGE
  IfSilent done
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON1 "$(OneMoreChance)" IDNO done
  Abort
  done:
FunctionEnd

Section "Uninstall"
  Call un.CloseChoc
  ; Gives the Windows taskbar back (and clears the "hide it" preference).
  IfFileExists "$INSTDIR\${MAINEXE}" 0 +2
  ExecWait '"$INSTDIR\${MAINEXE}" --restore-taskbar'
  ; "Start with Windows": the logon task ("Choc (<user SID>)", only choc.exe knows the name) and
  ; the Run entry of older versions.
  IfFileExists "$INSTDIR\${MAINEXE}" 0 +2
  ExecWait '"$INSTDIR\${MAINEXE}" --remove-autostart'
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Choc"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Choc"

  ; The sparse package (notifications) points at this folder: drop it if it was registered.
  nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Get-AppxPackage -Name Choc.Bar | Remove-AppxPackage"`
  Pop $0

  Delete "$INSTDIR\${MAINEXE}"
  Delete "$INSTDIR\choc.msix"
  Delete "$INSTDIR\ChocDev.cer"
  Delete "$INSTDIR\register-package.ps1"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  Delete "$SMPROGRAMS\${DISPLAYNAME}.lnk"
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"
  Delete "$DESKTOP\${DISPLAYNAME}.lnk"
  RMDir /r "${WEBVIEW_DATA}\EBWebView"
  RMDir "${WEBVIEW_DATA}"

  ; Settings and pinned apps (%APPDATA%\dev.choc.bar) are kept unless the user asks.
  IfSilent keepsettings
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(DeleteSettings)" IDNO keepsettings
  RMDir /r "$APPDATA\dev.choc.bar"
  keepsettings:

  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegKey HKCU "${MANUKEY}"
  DeleteRegKey /ifempty HKCU "Software\${MANUFACTURER}"
SectionEnd
