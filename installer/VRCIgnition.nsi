; VRC Ignition installer (NSIS, per-user, no administrator rights).
;
; The product name lives in the single define below (plus the exe
; file name); a rename changes it here and in the Rust PRODUCT_NAME
; constant only.
;
; Build (from the repository root, after building the release exe):
;   makensis -DPRODUCT_VERSION=<the Cargo package version> \
;            -DINPUT_EXE=target\x86_64-pc-windows-msvc\release\VRCIgnition.exe \
;            -DOUTFILE=VRCIgnition-Setup.exe installer\VRCIgnition.nsi
; The product version lives in Cargo.toml only (SPEC section 9);
; release builds pass it in as above. PRODUCT_VERSION has a default
; below so a plain `makensis installer\VRCIgnition.nsi` also
; works, but such a build can carry a stale version.
;
; Behavior:
; - The installer and the uninstaller refuse to run while the app
;   itself is running (detected through its single-instance mutex):
;   the app lives in the tray, and replacing or deleting the exe of
;   a running process would fail partway through.
; - Fresh install: installs the exe into
;   %LOCALAPPDATA%\Programs\VRC Ignition, creates a Start Menu
;   shortcut (a desktop shortcut is an optional component, off by
;   default), and registers the uninstaller under
;   HKCU\...\Uninstall\VRC Ignition (Apps & Features).
; - Already installed (the uninstall key exists): a choice page
;   offers Repair or Uninstall before anything is written.
;   Repair reinstalls the program files in place (the directory
;   page is skipped; the existing folder is kept); config.json sits
;   next to the exe and is never written by this installer, so
;   settings are preserved. Uninstall runs the installed
;   uninstaller and quits; if the uninstaller file is missing, the
;   user is told and setup continues with an install instead.
; - Languages: the installer offers English and Japanese
;   (MUI_LANGDLL, remembered per-user in the registry value
;   InstallerLanguage under the uninstall key). The chosen
;   language is also written as "Language" ("en"/"ja") under the
;   install key, where the app reads it as its default UI
;   language on first run (SPEC 2.12). The uninstaller asks in
;   the remembered language (MUI_UNGETLANGUAGE).
; - Update mode (/UPDATE, passed by the app's self-update): no
;   language dialog (the remembered language is used), no
;   Repair/Uninstall choice and no page but the progress page;
;   instead of refusing while the app runs, setup waits for the
;   app to exit (its single-instance mutex disappears, up to
;   about 30 seconds), installs over the existing folder, and
;   relaunches the app at the end.
; - Uninstall removes the program files, the shortcuts, the
;   uninstall registration, and the app's Start-on-login Run value
;   (only when that value points at this install's exe; a portable
;   copy elsewhere may own it). It asks whether to also remove the
;   settings (config.json); the default answer is No, and declining
;   keeps config.json (and its .bak) in the install folder, which
;   then stays on disk.

!ifndef PRODUCT_NAME
  !define PRODUCT_NAME "VRC Ignition"
!endif
!ifndef PRODUCT_VERSION
  !define PRODUCT_VERSION "0.1.0"
!endif
!ifndef INPUT_EXE
  !define INPUT_EXE "..\target\x86_64-pc-windows-msvc\release\VRCIgnition.exe"
!endif
!ifndef OUTFILE
  !define OUTFILE "VRCIgnition-Setup.exe"
!endif

!define EXE_NAME "VRCIgnition.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}"
!define INSTALL_KEY "Software\${PRODUCT_NAME}"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${PRODUCT_NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT_NAME}"
InstallDirRegKey HKCU "${INSTALL_KEY}" "InstallDir"
RequestExecutionLevel user
Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "nsDialogs.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!insertmacro GetParameters
!insertmacro GetOptions

!define MUI_ABORTWARNING

; The language selection dialog remembers its choice per-user
; under the uninstall key, so later setups and updates reuse it.
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${UNINSTALL_KEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "InstallerLanguage"

; Pages. The repair/uninstall choice page is custom and only shown
; when an existing install is detected (see ChoicePageShow). The
; directory page is skipped in that case (see DirectoryPagePre):
; Repair installs into the existing folder, not a new one. In
; /UPDATE mode every page but the progress page is skipped (the
; PRE functions below).
!define MUI_PAGE_CUSTOMFUNCTION_PRE WelcomePagePre
!insertmacro MUI_PAGE_WELCOME
Page custom ChoicePageShow ChoicePageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE ComponentsPagePre
!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_PRE DirectoryPagePre
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_PRE FinishPagePre
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_WELCOME
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Japanese"

Var ExistingInstallDir
Var UpdateMode ; 1 when started with /UPDATE by the app's self-update
Var ChoiceDialog
Var ChoiceRepair
Var ChoiceUninstall
Var ChoiceAction ; 0 = install/repair, 1 = uninstall

; Refuses to continue while the app itself is running, detected
; through the same single-instance mutex the app creates
; (src/instance.rs). SYNCHRONIZE access is enough to test that the
; mutex exists. The app is tray-resident, so this is the common
; case, not an edge case: replacing or deleting a running exe
; fails partway through an install or uninstall.
!macro CHECK_NOT_RUNNING
  System::Call 'kernel32::OpenMutex(i 0x00100000, i 0, t "Local\VRCIgnitionSingleInstance") i .r0'
  ${If} $0 != 0
    System::Call 'kernel32::CloseHandle(i $0)'
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_RUNNING)"
    Abort
  ${EndIf}
!macroend

; Update mode counterpart of CHECK_NOT_RUNNING: the app is
; expected to be running (it started this installer), so wait
; for its single-instance mutex to disappear as it exits. About
; 30 seconds of retries, then give up with a message.
!macro WAIT_FOR_APP_EXIT
  StrCpy $9 0
  update_wait_loop:
    System::Call 'kernel32::OpenMutex(i 0x00100000, i 0, t "Local\VRCIgnitionSingleInstance") i .r0'
    ${If} $0 == 0
      Goto update_wait_done
    ${EndIf}
    System::Call 'kernel32::CloseHandle(i $0)'
    IntOp $9 $9 + 1
    ${If} $9 >= 60
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_UPDATE_STILL_RUNNING)"
      Abort
    ${EndIf}
    Sleep 500
    Goto update_wait_loop
  update_wait_done:
!macroend

; ----------------------------------------------------------------
; Installer
; ----------------------------------------------------------------

Function .onInit
  StrCpy $UpdateMode 0
  ${GetParameters} $R0
  ${GetOptions} $R0 "/UPDATE" $0
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}
  ${If} $UpdateMode == 1
    ; No language dialog in update mode: reuse the remembered
    ; language when there is one.
    ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallerLanguage"
    ${If} $0 != ""
      StrCpy $LANGUAGE $0
    ${EndIf}
    !insertmacro WAIT_FOR_APP_EXIT
  ${Else}
    !insertmacro MUI_LANGDLL_DISPLAY
    !insertmacro CHECK_NOT_RUNNING
  ${EndIf}
  StrCpy $ChoiceAction 0
  ; Detection: the uninstall registration is written by every
  ; install, so its presence means the product is installed.
  ReadRegStr $ExistingInstallDir HKCU "${INSTALL_KEY}" "InstallDir"
  ${If} $ExistingInstallDir != ""
    ; Install into the existing folder so Repair replaces the
    ; files of the existing install.
    StrCpy $INSTDIR $ExistingInstallDir
  ${EndIf}
FunctionEnd

Function WelcomePagePre
  ${If} $UpdateMode == 1
    Abort
  ${EndIf}
FunctionEnd

Function ComponentsPagePre
  ${If} $UpdateMode == 1
    Abort
  ${EndIf}
FunctionEnd

Function FinishPagePre
  ${If} $UpdateMode == 1
    Abort
  ${EndIf}
FunctionEnd

Function DirectoryPagePre
  ${If} $UpdateMode == 1
    ; An update installs where the app already is: the existing
    ; folder, or the standard folder for a portable run (the
    ; self-update hand-off in SPEC 2.11). No folder to pick.
    Abort
  ${EndIf}
  ${If} $ExistingInstallDir != ""
    ; An existing install means Repair (the uninstall choice quits
    ; before this page): the files go into the existing folder, so
    ; there is no directory to pick. Without this, choosing another
    ; folder would move the install record and strand the original
    ; install in place.
    Abort
  ${EndIf}
FunctionEnd

Function ChoicePageShow
  ${If} $UpdateMode == 1
    Abort ; an update is always an install over the existing copy
  ${EndIf}
  ${If} $ExistingInstallDir == ""
    Abort ; no existing install: skip the choice page
  ${EndIf}
  nsDialogs::Create 1018
  Pop $ChoiceDialog
  ${If} $ChoiceDialog == error
    Abort
  ${EndIf}
  ${NSD_CreateLabel} 0 0 100% 12u "$(CHOICE_INSTALLED_IN)"
  ${NSD_CreateLabel} 0 12u 100% 12u "$ExistingInstallDir"
  ${NSD_CreateRadioButton} 0 32u 100% 12u "$(CHOICE_REPAIR)"
  Pop $ChoiceRepair
  ${NSD_CreateRadioButton} 0 48u 100% 12u "$(CHOICE_UNINSTALL)"
  Pop $ChoiceUninstall
  ${NSD_Check} $ChoiceRepair
  nsDialogs::Show
FunctionEnd

Function ChoicePageLeave
  ${NSD_GetState} $ChoiceUninstall $0
  ${If} $0 == ${BST_CHECKED}
    ${If} ${FileExists} "$ExistingInstallDir\Uninstall.exe"
      StrCpy $ChoiceAction 1
      ; Run the installed uninstaller and wait for it; _? keeps it
      ; from copying itself to the temp folder, so it runs in place.
      ExecWait '"$ExistingInstallDir\Uninstall.exe" _?=$ExistingInstallDir' $0
      ; An uninstaller run with _?= cannot delete itself, so on
      ; success remove its file and the (then empty) folder here.
      ; The Apps & Features path is unaffected: that copy runs from
      ; the temp folder and deletes the original as usual. A
      ; cancelled or failed uninstall (nonzero exit) leaves both
      ; alone.
      ${If} $0 == 0
        Delete "$ExistingInstallDir\Uninstall.exe"
        RMDir "$ExistingInstallDir"
      ${EndIf}
      Quit
    ${Else}
      ; The install record exists but the uninstaller is gone:
      ; without this check the ExecWait would fail silently and
      ; setup would just end. Tell the user and fall through to a
      ; normal install over the existing folder instead.
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_NO_UNINSTALLER)"
      StrCpy $ChoiceAction 0
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "$(SEC_MAIN_NAME)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  ; Only the program exe is installed. config.json is created by the
  ; app next to the exe and is deliberately not part of the install,
  ; so Repair can never overwrite the user's settings.
  File "/oname=${EXE_NAME}" "${INPUT_EXE}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Start Menu shortcut.
  CreateDirectory "$SMPROGRAMS\${PRODUCT_NAME}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\${PRODUCT_NAME}.lnk" "$INSTDIR\${EXE_NAME}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall.lnk" "$INSTDIR\Uninstall.exe"

  ; Install record and Apps & Features registration. The chosen
  ; language is recorded with the install record; the app reads
  ; it as the default UI language while its config has none yet.
  WriteRegStr HKCU "${INSTALL_KEY}" "InstallDir" "$INSTDIR"
  ${If} $LANGUAGE == ${LANG_JAPANESE}
    WriteRegStr HKCU "${INSTALL_KEY}" "Language" "ja"
  ${Else}
    WriteRegStr HKCU "${INSTALL_KEY}" "Language" "en"
  ${EndIf}
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${EXE_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section /o "$(SEC_DESKTOP_NAME)" SecDesktop
  CreateShortcut "$DESKTOP\${PRODUCT_NAME}.lnk" "$INSTDIR\${EXE_NAME}"
SectionEnd

LangString MSG_RUNNING ${LANG_ENGLISH} "${PRODUCT_NAME} is running. Close it first (it may be in the system tray), then run this again."
LangString MSG_RUNNING ${LANG_JAPANESE} "${PRODUCT_NAME} が起動中です。先に終了してから（システムトレイに入っていることがあります）、もう一度実行してください。"
LangString MSG_UPDATE_STILL_RUNNING ${LANG_ENGLISH} "${PRODUCT_NAME} did not exit. Close it, then run the update again."
LangString MSG_UPDATE_STILL_RUNNING ${LANG_JAPANESE} "${PRODUCT_NAME} が終了しませんでした。終了してから、もう一度更新してください。"
LangString CHOICE_INSTALLED_IN ${LANG_ENGLISH} "${PRODUCT_NAME} is already installed in:"
LangString CHOICE_INSTALLED_IN ${LANG_JAPANESE} "${PRODUCT_NAME} は次のフォルダにインストール済みです："
LangString CHOICE_REPAIR ${LANG_ENGLISH} "Repair - reinstall the program files (settings are kept)"
LangString CHOICE_REPAIR ${LANG_JAPANESE} "修復 - プログラムファイルを再インストールします（設定は保持されます）"
LangString CHOICE_UNINSTALL ${LANG_ENGLISH} "Uninstall - remove ${PRODUCT_NAME} from this computer"
LangString CHOICE_UNINSTALL ${LANG_JAPANESE} "アンインストール - ${PRODUCT_NAME} をこのコンピューターから削除します"
LangString MSG_NO_UNINSTALLER ${LANG_ENGLISH} "The uninstaller was not found in $ExistingInstallDir, so the existing install cannot be removed here. Setup will continue with an install over it."
LangString MSG_NO_UNINSTALLER ${LANG_JAPANESE} "$ExistingInstallDir にアンインストーラが見つからないため、既存のインストールをここでは削除できません。代わりに上書きインストールを続けます。"
LangString MSG_REMOVE_SETTINGS ${LANG_ENGLISH} "Also remove the settings (config.json) from $INSTDIR? Choose No to keep them."
LangString MSG_REMOVE_SETTINGS ${LANG_JAPANESE} "$INSTDIR の設定（config.json）も削除しますか？「いいえ」を選ぶと設定は残ります。"
LangString SEC_MAIN_NAME ${LANG_ENGLISH} "${PRODUCT_NAME} (required)"
LangString SEC_MAIN_NAME ${LANG_JAPANESE} "${PRODUCT_NAME}（必須）"
LangString SEC_DESKTOP_NAME ${LANG_ENGLISH} "Desktop shortcut"
LangString SEC_DESKTOP_NAME ${LANG_JAPANESE} "デスクトップショートカット"
LangString DESC_SecMain ${LANG_ENGLISH} "The VRC Ignition program files and Start Menu shortcuts."
LangString DESC_SecMain ${LANG_JAPANESE} "VRC Ignition のプログラムファイルとスタートメニューのショートカットです。"
LangString DESC_SecDesktop ${LANG_ENGLISH} "Adds a shortcut to the desktop."
LangString DESC_SecDesktop ${LANG_JAPANESE} "デスクトップにショートカットを追加します。"
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} $(DESC_SecMain)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} $(DESC_SecDesktop)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; After an update install, relaunch the app: the update flow
; starts from the running app, so the user expects it back.
Function .onInstSuccess
  ${If} $UpdateMode == 1
    Exec '"$INSTDIR\${EXE_NAME}"'
  ${EndIf}
FunctionEnd

; ----------------------------------------------------------------
; Uninstaller
; ----------------------------------------------------------------

Function un.onInit
  ; Language first, so even the running-app refusal below is
  ; shown in the language the installer recorded.
  !insertmacro MUI_UNGETLANGUAGE
  !insertmacro CHECK_NOT_RUNNING
FunctionEnd

Section "Uninstall"
  Delete "$INSTDIR\${EXE_NAME}"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}\${PRODUCT_NAME}.lnk"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT_NAME}"
  Delete "$DESKTOP\${PRODUCT_NAME}.lnk"

  ; The app's Start on Windows login value must not be left pointing
  ; at a deleted exe — but only remove it when it points at this
  ; install's exe. The value's data is the exe path in double
  ; quotes (see run_value_data in src/platform.rs); a portable copy
  ; elsewhere writes the same value name for its own path, and its
  ; login start must survive this uninstall.
  ReadRegStr $0 HKCU "${RUN_KEY}" "${PRODUCT_NAME}"
  ${If} $0 == '"$INSTDIR\${EXE_NAME}"'
    DeleteRegValue HKCU "${RUN_KEY}" "${PRODUCT_NAME}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "${INSTALL_KEY}"

  ; Settings live next to the exe. Removing them is the user's
  ; choice; the default is to keep them. MB_DEFBUTTON2 makes "No"
  ; the focused button.
  MessageBox MB_YESNO|MB_DEFBUTTON2 \
    "$(MSG_REMOVE_SETTINGS)" \
    /SD IDNO IDYES remove_settings IDNO keep_settings
  remove_settings:
    Delete "$INSTDIR\config.json"
    Delete "$INSTDIR\config.json.bak"
    Delete "$INSTDIR\config.json.tmp"
  keep_settings:
  Delete "$INSTDIR\Uninstall.exe"
  ; Without /r: the folder is removed only when nothing (kept
  ; settings included) remains in it.
  RMDir "$INSTDIR"
SectionEnd
