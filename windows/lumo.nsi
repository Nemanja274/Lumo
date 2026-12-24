; Lumo 2.0 — instalacija za Windows 10/11 (64-bit), za trenutnog korisnika (bez administratora).
; Pravljenje: makensis -DVERSION=2.0.0 -DSRC=<folder sa lumo.exe> lumo.nsi

; 64-bitni instalater (kao i program): na 32-bitnom Windows-u se ni ne pokreće
Target amd64-unicode
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!ifndef VERSION
  !define VERSION "2.0.5"
!endif
!ifndef SRC
  !define SRC "."
!endif

!define APPNAME "Lumo"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumo"

Name "${APPNAME}"
OutFile "Lumo-${VERSION}-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Lumo"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUninstDetails show
BrandingText "Lumo ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=0 "ProductName" "Lumo"
VIAddVersionKey /LANG=0 "FileDescription" "Lumo — Installer"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "LegalCopyright" "GPL-3.0-or-later"

!define MUI_ICON "..\app\assets\lumo.ico"
!define MUI_UNICON "..\app\assets\lumo.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\lumo.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Lumo"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ; ne radi dok je Lumo otvoren (exe bi bio zaključan); klasa prozora je winit-ova, da se ne bi
  ; pomešao sa Explorer prozorom foldera "Lumo"
  FindWindow $0 "Window Class" "Lumo"
  ${If} $0 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Lumo is currently running. Please close it and run the installer again." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Section "Lumo" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"

  ; prelazak sa Python verzije (1.x, isti folder): libmpv ostaje, stari program se uklanja
  ${If} ${FileExists} "$INSTDIR\lumo\bin\libmpv-2.dll"
  ${AndIfNot} ${FileExists} "$INSTDIR\libmpv-2.dll"
    DetailPrint "Keeping libmpv from previous version"
    CopyFiles /SILENT "$INSTDIR\lumo\bin\libmpv-2.dll" "$INSTDIR\libmpv-2.dll"
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\lumo\app.py"
    DetailPrint "Removing previous (Python) version"
    RMDir /r "$INSTDIR\lumo"
    RMDir /r "$INSTDIR\.venv"
    RMDir /r "$INSTDIR\venv"
    Delete "$INSTDIR\requirements.txt"
    Delete "$INSTDIR\setup-windows.ps1"
    Delete "$INSTDIR\Instaliraj-Lumo.bat"
    Delete "$INSTDIR\install.sh"
    Delete "$INSTDIR\README.md"
  ${EndIf}

  File "${SRC}\lumo.exe"
  File "get-libmpv.ps1"
  File "LICENSE.txt"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Lumo"
  Delete "$SMPROGRAMS\Lumo\Preuzmi libmpv.lnk"
  Delete "$SMPROGRAMS\Lumo\Ukloni Lumo.lnk"
  CreateShortCut "$SMPROGRAMS\Lumo\Lumo.lnk" "$INSTDIR\lumo.exe" "" "$INSTDIR\lumo.exe" 0
  CreateShortCut "$SMPROGRAMS\Lumo\Download libmpv.lnk" "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" \
    '-NoProfile -ExecutionPolicy Bypass -NoExit -File "$INSTDIR\get-libmpv.ps1" -Force' "$INSTDIR\lumo.exe" 0
  CreateShortCut "$SMPROGRAMS\Lumo\Uninstall Lumo.lnk" "$INSTDIR\Uninstall.exe"
  ; stara prečica (Python verzija) direktno u Start meniju
  Delete "$SMPROGRAMS\Lumo.lnk"
  CreateShortCut "$DESKTOP\Lumo.lnk" "$INSTDIR\lumo.exe" "" "$INSTDIR\lumo.exe" 0

  ; libmpv (video): preuzima se sa GitHub-a ako ga nema
  ${IfNot} ${FileExists} "$INSTDIR\libmpv-2.dll"
    DetailPrint "Downloading libmpv (mpv for Windows)…"
    nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "$INSTDIR\get-libmpv.ps1" -Dir "$INSTDIR"'
    Pop $0
    ${IfNot} ${FileExists} "$INSTDIR\libmpv-2.dll"
      MessageBox MB_OK|MB_ICONEXCLAMATION "Failed to download libmpv (video) — check your internet connection.$\r$\nLater: Start Menu → Lumo → Download libmpv." /SD IDOK
    ${EndIf}
  ${EndIf}

  ; Programi i funkcije (deinstalacija)
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Lumo"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Lumo"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\lumo.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\lumo.exe"
  Delete "$INSTDIR\libmpv-2.dll"
  Delete "$INSTDIR\get-libmpv.ps1"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Lumo\Lumo.lnk"
  Delete "$SMPROGRAMS\Lumo\Download libmpv.lnk"
  Delete "$SMPROGRAMS\Lumo\Uninstall Lumo.lnk"
  Delete "$SMPROGRAMS\Lumo\Preuzmi libmpv.lnk"
  Delete "$SMPROGRAMS\Lumo\Ukloni Lumo.lnk"
  RMDir "$SMPROGRAMS\Lumo"
  Delete "$DESKTOP\Lumo.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  ; podešavanja, biblioteka i preuzeti video ostaju (%APPDATA%\Lumo, Video\Lumo)
SectionEnd
