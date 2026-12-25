; Leveling Reality installer (per-user, no admin)
!define APP_NAME "Leveling Reality"
!define APP_VERSION "0.1.0"
!define PUBLISHER "Shawn Rodis"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "LevelingReality-Setup-${APP_VERSION}.exe"
Unicode True
RequestExecutionLevel user
SetCompressor /SOLID lzma
InstallDir "$LOCALAPPDATA\Programs\Leveling Reality"
InstallDirRegKey HKCU "Software\LevelingReality" "InstallDir"

!include "MUI2.nsh"
!define MUI_ABORTWARNING
!define MUI_ICON "..\assets\icon.ico"
!define MUI_UNICON "..\assets\icon.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Leveling Reality"
  SetOutPath "$INSTDIR"
  ; Locked exe (silent update race): rename the running copy away
  ; first so the new file always lands.
  IfFileExists "$INSTDIR\LevelingReality.exe" 0 +2
    Rename "$INSTDIR\LevelingReality.exe" "$INSTDIR\LevelingReality.exe.old"
  File "..\bundle\LevelingReality.exe"
  Delete "$INSTDIR\LevelingReality.exe.old"
  File /oname=LevelingReality-icon.ico "..\assets\icon.ico"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\LevelingReality" "InstallDir" "$INSTDIR"
  CreateDirectory "$SMPROGRAMS\Leveling Reality"
  CreateShortcut "$SMPROGRAMS\Leveling Reality\Leveling Reality.lnk" "$INSTDIR\LevelingReality.exe" "" "$INSTDIR\LevelingReality-icon.ico"
  CreateShortcut "$DESKTOP\Leveling Reality.lnk" "$INSTDIR\LevelingReality.exe" "" "$INSTDIR\LevelingReality-icon.ico"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)'
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\LevelingReality.exe"
  Delete "$INSTDIR\LevelingReality.exe.old"
  Delete "$INSTDIR\LevelingReality-icon.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Leveling Reality\Leveling Reality.lnk"
  RMDir "$SMPROGRAMS\Leveling Reality"
  Delete "$DESKTOP\Leveling Reality.lnk"
  DeleteRegKey HKCU "Software\LevelingReality"
SectionEnd
