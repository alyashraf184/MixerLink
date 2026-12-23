; Optional installer, built by build_release.ps1 when NSIS is available.
; Installs for the current user only, so it never asks for administrator rights.
Unicode true
!ifndef VERSION | STAGE | OUTFILE
  !error "Run build_release.ps1; it passes VERSION, STAGE and OUTFILE."
!endif

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MixerLink"

Name "MixerLink ${VERSION}"
OutFile "${OUTFILE}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\MixerLink"
SetCompressor /SOLID lzma
ShowInstDetails show

Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Function .onInit
  ; The folder is fixed: the uninstaller removes folders inside it, so it must be ours.
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\MixerLink"
FunctionEnd

Section "MixerLink"
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File /r "${STAGE}\*"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\MixerLink.lnk" "$INSTDIR\mixerlink-ui.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "MixerLink"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

; Settings, received files, the FL Studio script and the firewall rule stay.
; scripts\uninstall_all.ps1 removes those; run it before uninstalling.
Section "Uninstall"
  SetShellVarContext current
  StrCmp "$INSTDIR" "$LOCALAPPDATA\Programs\MixerLink" +2
    Abort "Unexpected install folder. Nothing was removed."
  Delete "$SMPROGRAMS\MixerLink.lnk"
  RMDir /r "$INSTDIR\docs"
  RMDir /r "$INSTDIR\fl_bridge"
  RMDir /r "$INSTDIR\scripts"
  Delete "$INSTDIR\mixerlink-ui.exe"
  Delete "$INSTDIR\mixerlink-cli.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\SECURITY.md"
  Delete "$INSTDIR\THIRD_PARTY_LICENSES.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
