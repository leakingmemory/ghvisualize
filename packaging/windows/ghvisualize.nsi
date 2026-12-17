# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

# NSIS installer for ghvisualize on Windows. Built by the GitHub workflow:
#   makensis -DVERSION=0.1.0 -DSOURCE=<dir with ghvisualize.exe> \
#            -DFILES=<install-files.nsh> -DUNFILES=<uninstall-files.nsh> \
#            -DLICENSE=<license.txt> -DOUTFILE=<setup.exe> ghvisualize.nsi
# install-files.nsh / uninstall-files.nsh list the files one by one, so the
# uninstaller removes exactly what was installed and nothing else.

Unicode true
SetCompressor /SOLID lzma

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef OUTFILE
  !define OUTFILE "ghvisualize-${VERSION}-setup.exe"
!endif

!define NAME "ghvisualize"
!define PUBLISHER "Jan-Espen Oversand"
!define URL "https://github.com/leakingmemory/ghvisualize"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ghvisualize"

Name "${NAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\ghvisualize"
InstallDirRegKey HKLM "Software\ghvisualize" "InstallDir"
RequestExecutionLevel admin
ShowInstDetails show
ShowUninstDetails show

# File properties of the installer itself (VIProductVersion needs four numbers).
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${NAME} installer"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "LegalCopyright" "Copyright (C) 2026 ${PUBLISHER}, GPL-3.0-or-later"

!include "MUI2.nsh"
!include "x64.nsh"

!define MUI_ICON "${SOURCE}/ghvisualize.ico"
!define MUI_UNICON "${SOURCE}/ghvisualize.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\ghvisualize.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start ghvisualize"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "ghvisualize needs 64-bit Windows."
    Abort
  ${EndIf}
  SetRegView 64
FunctionEnd

Function un.onInit
  SetRegView 64
FunctionEnd

Section "ghvisualize" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  !include "${FILES}"
  File "${SOURCE}/ghvisualize.ico"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "Software\ghvisualize" "InstallDir" "$INSTDIR"

  # Add or remove programs
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayName" "${NAME}"
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTKEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKLM "${UNINSTKEY}" "URLInfoAbout" "${URL}"
  WriteRegStr HKLM "${UNINSTKEY}" "DisplayIcon" "$INSTDIR\ghvisualize.exe,0"
  WriteRegStr HKLM "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTKEY}" "NoRepair" 1
  !ifdef SIZE_KB
    WriteRegDWORD HKLM "${UNINSTKEY}" "EstimatedSize" ${SIZE_KB}
  !endif

  # For every user: the Start menu entry.
  SetShellVarContext all
  CreateShortcut "$SMPROGRAMS\ghvisualize.lnk" "$INSTDIR\ghvisualize.exe" "" "$INSTDIR\ghvisualize.exe" 0
SectionEnd

Section /o "Desktop shortcut" SecDesktop
  SetShellVarContext all
  CreateShortcut "$DESKTOP\ghvisualize.lnk" "$INSTDIR\ghvisualize.exe" "" "$INSTDIR\ghvisualize.exe" 0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "ghvisualize and its documentation."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "A shortcut to ghvisualize on the desktop of every user."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetShellVarContext all
  Delete "$SMPROGRAMS\ghvisualize.lnk"
  Delete "$DESKTOP\ghvisualize.lnk"

  # Exactly what was installed: nothing else in the folder is touched.
  !include "${UNFILES}"
  Delete "$INSTDIR\ghvisualize.ico"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKLM "${UNINSTKEY}"
  DeleteRegKey HKLM "Software\ghvisualize"
SectionEnd
