; Installs Velo for the current user, without administrator rights.
; makensis -DVERSION=... -DFILES=folder -DOUT=setup.exe velo.nsi
Unicode true
SetCompressor /SOLID lzma
!include MUI2.nsh
!include FileFunc.nsh

Name "Velo"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Velo"
InstallDirRegKey HKCU "Software\Velo" "Folder"
RequestExecutionLevel user
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Velo"
VIAddVersionKey "FileDescription" "Velo installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Matnazar Matnazarov"

!define MUI_ICON "..\..\assets\velo.ico"
!define MUI_UNICON "..\..\assets\velo.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\velo.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "Uzbek"

!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Velo"

; Offers Velo under "Open with". What opens by default stays as it is.
!macro offer EXT
  WriteRegStr HKCU "Software\Classes\${EXT}\OpenWithProgids" "Velo.Video" ""
  WriteRegStr HKCU "Software\Velo\Capabilities\FileAssociations" "${EXT}" "Velo.Video"
!macroend
!macro withdraw EXT
  DeleteRegValue HKCU "Software\Classes\${EXT}\OpenWithProgids" "Velo.Video"
!macroend
!macro each DO
  !insertmacro ${DO} ".mp4"
  !insertmacro ${DO} ".m4v"
  !insertmacro ${DO} ".mkv"
  !insertmacro ${DO} ".webm"
  !insertmacro ${DO} ".mov"
  !insertmacro ${DO} ".ts"
  !insertmacro ${DO} ".m2ts"
  !insertmacro ${DO} ".mts"
  !insertmacro ${DO} ".mpg"
  !insertmacro ${DO} ".mpeg"
  !insertmacro ${DO} ".vob"
!macroend

Section
  SetOutPath "$INSTDIR"
  File "${FILES}\velo.exe"
  File "${FILES}\LICENSE"
  File "${FILES}\THIRD-PARTY.html"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Velo.lnk" "$INSTDIR\velo.exe"

  WriteRegStr HKCU "Software\Velo" "Folder" "$INSTDIR"
  WriteRegStr HKCU "Software\Classes\Velo.Video" "" "Video"
  WriteRegStr HKCU "Software\Classes\Velo.Video\DefaultIcon" "" "$INSTDIR\velo.exe,0"
  WriteRegStr HKCU "Software\Classes\Velo.Video\shell\open\command" "" '"$INSTDIR\velo.exe" "%1"'
  WriteRegStr HKCU "Software\Velo\Capabilities" "ApplicationName" "Velo"
  WriteRegStr HKCU "Software\Velo\Capabilities" "ApplicationDescription" "Fast, light video player"
  WriteRegStr HKCU "Software\RegisteredApplications" "Velo" "Software\Velo\Capabilities"
  !insertmacro each offer

  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "Velo"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\velo.exe"
  WriteRegStr HKCU "${UNINSTALL}" "Publisher" "Matnazar Matnazarov"
  WriteRegStr HKCU "${UNINSTALL}" "URLInfoAbout" "https://github.com/Matnazar-Matnazarov/velo"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" "$0"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

; Settings and remembered positions stay, for the next installation.
Section "Uninstall"
  Delete "$INSTDIR\velo.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY.html"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Velo.lnk"
  !insertmacro each withdraw
  DeleteRegKey HKCU "Software\Classes\Velo.Video"
  DeleteRegValue HKCU "Software\RegisteredApplications" "Velo"
  DeleteRegKey HKCU "Software\Velo"
  DeleteRegKey HKCU "${UNINSTALL}"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd
