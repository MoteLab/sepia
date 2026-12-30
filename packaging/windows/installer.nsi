; Sepia Windows current-user NSIS installer.
; Silent installs accept /S, /ASSOC=1|0, /DESKTOP=1|0, and /D=<install dir> (must be last).

Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "Sections.nsh"
!include "FileFunc.nsh"

Name "Sepia"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Sepia"
InstallDirRegKey HKCU "Software\Sepia" "InstallDir"

Icon "${SOURCE}\sepia.ico"
UninstallIcon "${SOURCE}\sepia.ico"

VIProductVersion "${VIVERSION}"
VIAddVersionKey /LANG=1033 "ProductName" "Sepia"
VIAddVersionKey /LANG=1033 "FileDescription" "Sepia EPUB Reader Installer"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "Sepia Contributors"

!define MUI_ABORTWARNING
!define MUI_ICON "${SOURCE}\sepia.ico"
!define MUI_UNICON "${SOURCE}\sepia.ico"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${SOURCE}\LICENSE-NOTICE.txt"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\sepia.exe"
!define MUI_FINISHPAGE_RUN_NOTCHECKED
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

LangString MainSection ${LANG_SIMPCHINESE} "Sepia 主程序与内置字体"
LangString MainSection ${LANG_ENGLISH} "Sepia Application & Bundled Fonts"
LangString MainDesc ${LANG_SIMPCHINESE} "安装 Sepia 主程序以及霞鹜文楷 GB Screen、Literata、JetBrains Mono 字体和对应许可文件。"
LangString MainDesc ${LANG_ENGLISH} "Installs Sepia along with LXGW WenKai GB Screen, Literata, and JetBrains Mono fonts and their OFL licenses."

LangString AssocSection ${LANG_SIMPCHINESE} "关联 .epub 电子书文件"
LangString AssocSection ${LANG_ENGLISH} "Associate .epub files"
LangString AssocDesc ${LANG_SIMPCHINESE} "将 Sepia 注册为 .epub 文件的打开方式，支持在资源管理器中双击或通过“打开方式”直接阅读。"
LangString AssocDesc ${LANG_ENGLISH} "Registers Sepia as an opener for .epub e-books in Windows Explorer."

LangString DesktopSection ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString DesktopSection ${LANG_ENGLISH} "Create Desktop shortcut"
LangString DesktopDesc ${LANG_SIMPCHINESE} "在桌面创建 Sepia 快捷方式。"
LangString DesktopDesc ${LANG_ENGLISH} "Creates a Sepia shortcut on your Desktop."

LangString SepiaRunning ${LANG_SIMPCHINESE} "Sepia 正在运行，请先关闭所有 Sepia 窗口后重试。"
LangString SepiaRunning ${LANG_ENGLISH} "Sepia is currently running. Please close all Sepia windows and retry."

!macro NotifyAssociationsChanged
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro WaitForSepia UN
  Function ${UN}WaitForSepia
    StrCpy $1 0
    check:
      ClearErrors
      IfFileExists "$INSTDIR\sepia.exe" 0 closed
      FileOpen $0 "$INSTDIR\sepia.exe" a
      FileClose $0
      IfErrors 0 closed
      IfSilent 0 ask
      IntOp $1 $1 + 1
      IntCmp $1 20 ask
      Sleep 250
      Goto check
    ask:
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(SepiaRunning)" /SD IDCANCEL IDRETRY check
      Abort
    closed:
  FunctionEnd
!macroend
!insertmacro WaitForSepia ""
!insertmacro WaitForSepia "un."

Section "$(MainSection)" SEC_MAIN
  SectionIn RO
  Call WaitForSepia
  SetShellVarContext current
  SetOutPath "$INSTDIR"

  AllowSkipFiles off
  File "${SOURCE}\sepia.exe"
  AllowSkipFiles on
  File "${SOURCE}\sepia.ico"
  File "${SOURCE}\LICENSE-MIT"
  File "${SOURCE}\LICENSE-APACHE"

  SetOutPath "$INSTDIR\assets\fonts"
  File "${SOURCE}\assets\fonts\LXGWWenKaiGBScreen.ttf"
  File "${SOURCE}\assets\fonts\Literata[opsz,wght].ttf"
  File "${SOURCE}\assets\fonts\Literata-Italic[opsz,wght].ttf"
  File "${SOURCE}\assets\fonts\NotoSansDevanagari-Regular.ttf"
  File "${SOURCE}\assets\fonts\SepiaTitles.ttf"
  File "${SOURCE}\assets\fonts\NotoSansSymbols2-Regular.ttf"
  File "${SOURCE}\assets\fonts\JetBrainsMono-Regular.ttf"
  File "${SOURCE}\assets\fonts\JetBrainsMono-Bold.ttf"

  SetOutPath "$INSTDIR\assets\fonts\licenses"
  File "${SOURCE}\assets\fonts\licenses\LXGWWenKai-OFL.txt"
  File "${SOURCE}\assets\fonts\licenses\Literata-OFL.txt"
  File "${SOURCE}\assets\fonts\licenses\NotoFallback-OFL.txt"
  File "${SOURCE}\assets\fonts\licenses\JetBrainsMono-OFL.txt"
  File "${SOURCE}\assets\fonts\licenses\NotoSansSC-OFL.txt"

  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0

  WriteRegStr HKCU "Software\Sepia" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "DisplayName" "Sepia"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "Publisher" "MoteLab"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "DisplayIcon" "$INSTDIR\sepia.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "UninstallString" '$\"$INSTDIR\uninstall.exe$\"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "QuietUninstallString" '$\"$INSTDIR\uninstall.exe$\" /S'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "EstimatedSize" "$0"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia" "NoRepair" 1

  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\App Paths\sepia.exe" "" "$INSTDIR\sepia.exe"

  WriteRegStr HKCU "Software\Classes\Applications\sepia.exe" "FriendlyAppName" "Sepia"
  WriteRegStr HKCU "Software\Classes\Applications\sepia.exe\DefaultIcon" "" "$INSTDIR\sepia.ico"
  WriteRegStr HKCU "Software\Classes\Applications\sepia.exe\shell\open\command" "" '"$INSTDIR\sepia.exe" "%1"'
  WriteRegStr HKCU "Software\Classes\Applications\sepia.exe\SupportedTypes" ".epub" ""

  WriteRegStr HKCU "Software\Classes\Sepia.EPUB" "" "EPUB 电子书"
  WriteRegStr HKCU "Software\Classes\Sepia.EPUB\DefaultIcon" "" "$INSTDIR\sepia.ico"
  WriteRegStr HKCU "Software\Classes\Sepia.EPUB\shell\open\command" "" '"$INSTDIR\sepia.exe" "%1"'

  Delete "$SMPROGRAMS\Sepia.lnk"
  CreateShortcut "$SMPROGRAMS\Sepia.lnk" "$INSTDIR\sepia.exe" "" "$INSTDIR\sepia.ico"

  ; Clear optional association/desktop choice markers before optional sections apply.
  WriteRegDWORD HKCU "Software\Sepia" "AssociateEpub" 0
  !insertmacro NotifyAssociationsChanged
SectionEnd

Section "$(AssocSection)" SEC_EPUB_ASSOC
  WriteRegStr HKCU "Software\Classes\.epub\OpenWithProgids" "Sepia.EPUB" ""
  ReadRegStr $0 HKCU "Software\Classes\.epub" ""
  StrCmp $0 "" 0 skip_default
    WriteRegStr HKCU "Software\Classes\.epub" "" "Sepia.EPUB"
  skip_default:
  WriteRegDWORD HKCU "Software\Sepia" "AssociateEpub" 1
  !insertmacro NotifyAssociationsChanged
SectionEnd

Section /o "$(DesktopSection)" SEC_DESKTOP
  CreateShortcut "$DESKTOP\Sepia.lnk" "$INSTDIR\sepia.exe" "" "$INSTDIR\sepia.ico"
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN} "$(MainDesc)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_EPUB_ASSOC} "$(AssocDesc)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "$(DesktopDesc)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Function .onInit
  ${GetParameters} $1
  ClearErrors
  ${GetOptions} $1 "/ASSOC=" $2
  IfErrors assoc_done
  StrCmp $2 "0" 0 assoc_done
  !insertmacro UnselectSection ${SEC_EPUB_ASSOC}
  assoc_done:

  ClearErrors
  ${GetOptions} $1 "/DESKTOP=" $2
  IfErrors desktop_done
  StrCmp $2 "1" 0 desktop_done
  !insertmacro SelectSection ${SEC_DESKTOP}
  desktop_done:
FunctionEnd

Section "Uninstall"
  Call un.WaitForSepia
  SetShellVarContext current

  Delete "$SMPROGRAMS\Sepia.lnk"
  Delete "$DESKTOP\Sepia.lnk"

  Delete "$INSTDIR\sepia.exe"
  Delete "$INSTDIR\sepia.ico"
  Delete "$INSTDIR\LICENSE-MIT"
  Delete "$INSTDIR\LICENSE-APACHE"
  Delete "$INSTDIR\uninstall.exe"

  Delete "$INSTDIR\assets\fonts\licenses\LXGWWenKai-OFL.txt"
  Delete "$INSTDIR\assets\fonts\licenses\Literata-OFL.txt"
  Delete "$INSTDIR\assets\fonts\licenses\NotoFallback-OFL.txt"
  Delete "$INSTDIR\assets\fonts\licenses\JetBrainsMono-OFL.txt"
  Delete "$INSTDIR\assets\fonts\licenses\NotoSansSC-OFL.txt"
  RMDir "$INSTDIR\assets\fonts\licenses"

  Delete "$INSTDIR\assets\fonts\LXGWWenKaiGBScreen.ttf"
  Delete "$INSTDIR\assets\fonts\Literata[opsz,wght].ttf"
  Delete "$INSTDIR\assets\fonts\Literata-Italic[opsz,wght].ttf"
  Delete "$INSTDIR\assets\fonts\NotoSansDevanagari-Regular.ttf"
  Delete "$INSTDIR\assets\fonts\SepiaTitles.ttf"
  Delete "$INSTDIR\assets\fonts\NotoSansSymbols2-Regular.ttf"
  Delete "$INSTDIR\assets\fonts\JetBrainsMono-Regular.ttf"
  Delete "$INSTDIR\assets\fonts\JetBrainsMono-Bold.ttf"
  RMDir "$INSTDIR\assets\fonts"
  RMDir "$INSTDIR\assets"
  RMDir "$INSTDIR"

  DeleteRegValue HKCU "Software\Classes\.epub\OpenWithProgids" "Sepia.EPUB"
  DeleteRegKey /ifempty HKCU "Software\Classes\.epub\OpenWithProgids"
  ReadRegStr $0 HKCU "Software\Classes\.epub" ""
  StrCmp $0 "Sepia.EPUB" 0 +2
    DeleteRegValue HKCU "Software\Classes\.epub" ""
  DeleteRegKey /ifempty HKCU "Software\Classes\.epub"

  DeleteRegKey HKCU "Software\Classes\Sepia.EPUB"
  DeleteRegKey HKCU "Software\Classes\Applications\sepia.exe"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\App Paths\sepia.exe"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sepia"
  DeleteRegKey HKCU "Software\Sepia"

  !insertmacro NotifyAssociationsChanged
SectionEnd
