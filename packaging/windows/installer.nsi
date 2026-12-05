; NSIS installer for FileSync (adapted from kicad-auto-importer's).
;
; Built by CI (.github/workflows/ci.yml) with every path passed in as an
; absolute, backslash-separated Windows path (makensis chdirs to this
; script's directory, and its `File` instruction has been seen failing on
; forward slashes):
;
;   makensis `
;     "-DEXE_PATH=<built filesync.exe>" `
;     "-DICO_PATH=<.ico from `filesync.exe --emit-ico`>" `
;     "-DPRODUCT_VERSION=<e.g. 0.1.0-pre1>" `
;     "-DFILE_VERSION=<strictly numeric X.Y.Z>" `
;     "-DOUT_FILE=<installer output path>" `
;     packaging/windows/installer.nsi
;
; Per-user install (no UAC prompt). The "Send with FileSync" Explorer verb
; is registered under HKCU by the app itself (`filesync integrate install`),
; so the installer and the in-app Settings toggle share one implementation.

!include "MUI2.nsh"

!ifndef EXE_PATH
  !error "EXE_PATH must be defined"
!endif
!ifndef ICO_PATH
  !error "ICO_PATH must be defined"
!endif
!ifndef PRODUCT_VERSION
  !define PRODUCT_VERSION "0.0.0"
!endif
!ifndef FILE_VERSION
  !define FILE_VERSION "0.0.0"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "FileSync-Setup.exe"
!endif

Name "FileSync"
OutFile "${OUT_FILE}"
Unicode true
InstallDir "$LOCALAPPDATA\Programs\FileSync"
InstallDirRegKey HKCU "Software\FileSync" "InstallDir"
RequestExecutionLevel user

!define MUI_ICON "${ICO_PATH}"
!define MUI_UNICON "${ICO_PATH}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\filesync.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch FileSync"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${FILE_VERSION}.0"
VIFileVersion "${FILE_VERSION}.0"
VIAddVersionKey "ProductName" "FileSync"
VIAddVersionKey "ProductVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "FileDescription" "FileSync installer"
VIAddVersionKey "LegalCopyright" "Sunip K. Mukherjee"

!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\FileSync"

Section "Install"
  SetOutPath "$INSTDIR"
  File "${EXE_PATH}"
  WriteRegStr HKCU "Software\FileSync" "InstallDir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateDirectory "$SMPROGRAMS\FileSync"
  CreateShortCut "$SMPROGRAMS\FileSync\FileSync.lnk" "$INSTDIR\filesync.exe"
  CreateShortCut "$SMPROGRAMS\FileSync\Uninstall.lnk" "$INSTDIR\Uninstall.exe"
  ; Start with Windows so the device can receive files without being opened.
  CreateShortCut "$SMSTARTUP\FileSync.lnk" "$INSTDIR\filesync.exe"

  ; "Send with FileSync" in Explorer's context menu.
  ExecWait '"$INSTDIR\filesync.exe" integrate install'

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "FileSync"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\filesync.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Sunip K. Mukherjee"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  ExecWait '"$INSTDIR\filesync.exe" integrate uninstall'
  Delete "$INSTDIR\filesync.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\FileSync\FileSync.lnk"
  Delete "$SMPROGRAMS\FileSync\Uninstall.lnk"
  RMDir "$SMPROGRAMS\FileSync"
  Delete "$SMSTARTUP\FileSync.lnk"

  DeleteRegKey HKCU "Software\FileSync"
  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
