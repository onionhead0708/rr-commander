; SPDX-License-Identifier: GPL-3.0-or-later
; Copyright (C) 2026 Raymond Chiu
;
; The Windows installer (ADR-000156), for this user only, so without
; administrator rights. Made by scripts/make-windows-package.sh, which gives
; FILES (folder), OUT, VERSION and NUMBERS (a.b.c.d).
; Without questions: setup.exe /S [/D=C:\folder], uninstall.exe /S.
; Exit code 2: refused (old Windows, or dblcmdr is running).

Unicode true
ManifestDPIAware true
ManifestSupportedOS all
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "WinVer.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"

!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\dblcmdr"

Name "RR Commander"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\dblcmdr"
InstallDirRegKey HKCU "${KEY}" "InstallLocation"
VIProductVersion "${NUMBERS}"
VIAddVersionKey "ProductName" "RR Commander"
VIAddVersionKey "FileDescription" "RR Commander setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "(C) 2026 Raymond Chiu, GPL-3.0-or-later"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_NODESC
!define MUI_FINISHPAGE_RUN "$INSTDIR\dblcmdr.exe"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Windows lets nobody write to a program that is running.
!macro NotRunning un
Function ${un}NotRunning
  again:
  IfFileExists "$INSTDIR\dblcmdr.exe" 0 done
  ClearErrors
  FileOpen $0 "$INSTDIR\dblcmdr.exe" a
  IfErrors 0 free
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Please close RR Commander first." /SD IDCANCEL IDRETRY again
  SetErrorLevel 2
  Quit
  free:
  FileClose $0
  done:
FunctionEnd
!macroend
!insertmacro NotRunning ""
!insertmacro NotRunning "un."

Function .onInit
  ; 1903 is the first with the libraries the program needs.
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
  ${OrIfNot} ${AtLeastBuild} 18362
    MessageBox MB_OK|MB_ICONSTOP "RR Commander needs Windows 11, or a 64-bit Windows 10 of version 1903 or later." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}
FunctionEnd

Section "RR Commander"
  SectionIn RO
  Call NotRunning
  SetOutPath "$INSTDIR"
  File "${FILES}\dblcmdr.exe"
  File "${FILES}\LICENSE.txt"
  File "${FILES}\third-party-licenses.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortCut "$SMPROGRAMS\RR Commander.lnk" "$INSTDIR\dblcmdr.exe"
  WriteRegStr HKCU "${KEY}" "DisplayName" "RR Commander"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\dblcmdr.exe"
  WriteRegStr HKCU "${KEY}" "Publisher" "Raymond Chiu"
  WriteRegStr HKCU "${KEY}" "URLInfoAbout" "https://github.com/onionhead0708/rr-commander"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
  SectionGetSize 0 $0
  WriteRegDWORD HKCU "${KEY}" "EstimatedSize" $0
SectionEnd

Section /o "Shortcut on the desktop"
  CreateShortCut "$DESKTOP\RR Commander.lnk" "$INSTDIR\dblcmdr.exe"
SectionEnd

; Only what was installed: the folder may hold other files. The settings in
; %APPDATA%\dblcmdr stay.
Section "Uninstall"
  Call un.NotRunning
  Delete "$INSTDIR\dblcmdr.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\third-party-licenses.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\RR Commander.lnk"
  Delete "$DESKTOP\RR Commander.lnk"
  DeleteRegKey HKCU "${KEY}"
SectionEnd
