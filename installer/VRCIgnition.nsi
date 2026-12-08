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
; - The installer and the uninstaller cannot replace or delete
;   the exe of a running app, so when the app itself is running
;   (detected through its single-instance mutex) they ask to quit
;   it first: the app is asked to exit through its named exit
;   event, which runs its normal exit path, and only when that
;   is unavailable (an older app) or does not end it do they fall
;   back to a graceful close, then — because the app lives in
;   the tray and minimize-to-tray turns a close into a hide — an
;   offer to force it. They continue only once the app has
;   exited, and abort otherwise.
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
; - The finish page offers a run checkbox (checked by default)
;   that starts the installed exe. The Repair path ends on the
;   same page, so the offer appears there too.
; - Update mode (/UPDATE, passed by the app's self-update): no
;   language dialog (the remembered language is used), no
;   Repair/Uninstall choice and no page but the progress page;
;   instead of refusing while the app runs, setup waits for the
;   app to exit (its single-instance mutex disappears, up to
;   about 30 seconds), installs over the existing folder, and
;   relaunches the app at the end.
; - Uninstall removes the program files, the shortcuts, the
;   uninstall registration, and the app's Start-on-login task
;   (only when the task's action points at this install's exe; a
;   portable copy elsewhere may own the task name), along with a
;   Start-on-login Run value left by an older version under the
;   same condition. A page before the uninstall asks
;   whether to keep the settings (config.json) with a checkbox,
;   checked by default; unchecking removes config.json (and its
;   .bak and .tmp) with the program files, while keeping them
;   leaves the install folder on disk.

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

; The installer and uninstaller carry the app icon: the same
; assets/icon.ico the exe embeds as its resource. The ifndef
; pattern matches the defines above and lets a build pass an
; absolute path instead (makensis builds whose icon loader does
; not resolve relative paths need one).
!ifndef MUI_ICON
  !define MUI_ICON "${__FILEDIR__}/../assets/icon.ico"
!endif
!ifndef MUI_UNICON
  !define MUI_UNICON "${__FILEDIR__}/../assets/icon.ico"
!endif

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
; The finish page offers to run the installed app; the checkbox
; is checked by default (MUI checks it unless
; MUI_FINISHPAGE_RUN_NOTCHECKED is defined). Update mode skips
; this page entirely (FinishPagePre), so the run option cannot
; fire there and the update relaunch in .onInstSuccess stays
; the only start in that flow.
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE_NAME}"
!define MUI_FINISHPAGE_RUN_TEXT "$(FINISH_RUN_TEXT)"
!define MUI_PAGE_CUSTOMFUNCTION_PRE FinishPagePre
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_WELCOME
!insertmacro MUI_UNPAGE_CONFIRM
; A custom page between the confirm and progress pages asks
; whether the settings stay (see un.KeepSettingsPageShow); the
; dialog the uninstall section used before asked the same
; question only after the program files were already gone.
UninstPage custom un.KeepSettingsPageShow un.KeepSettingsPageLeave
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
Var KeepSettings ; uninstaller: 1 keeps config.json (the default)
Var KeepSettingsCheck ; the keep-settings page's checkbox handle

; Sets $R8 from a process listing: 1 when a ${EXE_NAME} process
; exists, 0 when none does, -1 when tasklist could not be run.
; The listing runs through nsExec, so no console window appears.
; A process listing is the deciding signal for whether the app
; is gone: the single-instance mutex answers for as long as any
; process holds a handle to it, so it can outlive the app,
; while a process that no longer exists cannot come back. TAG
; keeps the search labels unique per insertion site.
!macro APP_PROCESS_RUNNING TAG
  nsExec::ExecToStack '"$SYSDIR\tasklist.exe" /FI "IMAGENAME eq ${EXE_NAME}" /NH'
  Pop $0
  Pop $1
  ${If} $0 == "error"
    StrCpy $R8 -1
    Goto app_process_done_${TAG}
  ${EndIf}
  StrCpy $R8 0
  StrLen $R7 $1
  StrLen $R6 "${EXE_NAME}"
  IntOp $R7 $R7 - $R6
  StrCpy $R5 0
  app_process_loop_${TAG}:
    ${If} $R5 > $R7
      Goto app_process_done_${TAG}
    ${EndIf}
    StrCpy $R4 $1 $R6 $R5
    ${If} $R4 == "${EXE_NAME}"
      StrCpy $R8 1
      Goto app_process_done_${TAG}
    ${EndIf}
    IntOp $R5 $R5 + 1
    Goto app_process_loop_${TAG}
  app_process_done_${TAG}:
!macroend

; Sets $R9: 1 while the app is running, 0 once it is gone. The
; state combines the app's single-instance mutex (the same one
; src/instance.rs creates) with the process listing above. The
; mutex handle opened here is closed again before the macro
; returns — no handle is held across a prompt, a kill or a
; wait, so the mutex object dies with the app. When the
; listing works it decides: a mutex that still answers with no
; process behind it is a stale object and does not count as
; running. Only when tasklist cannot run does the mutex answer
; decide on its own. TAG is passed through to the listing.
!macro APP_RUNNING TAG
  StrCpy $R9 0
  System::Call 'kernel32::OpenMutex(i 0x00100000, i 0, t "Local\VRCIgnitionSingleInstance") i .r0'
  ${If} $0 != 0
    System::Call 'kernel32::CloseHandle(i $0)'
    StrCpy $R9 1
  ${EndIf}
  !insertmacro APP_PROCESS_RUNNING ${TAG}
  ${If} $R8 == 0
    StrCpy $R9 0
  ${ElseIf} $R8 == 1
    StrCpy $R9 1
  ${EndIf}
!macroend

; Makes sure the app itself is not running. The app is
; tray-resident, so a running app is the common case, not an
; edge case. The user is asked once to quit it. The first
; request goes through the app's named exit event (see
; src/instance.rs): the app runs its normal exit path — the
; config save and the stop-on-exit handling included — and
; the state is polled for up to about 5 seconds. An app from
; before the event existed has nothing to open, and an app
; that does not exit on it falls through to the close
; signal: taskkill without /F, then the state is polled — a
; first check immediately, then every 500 ms for about 2
; seconds. Minimize-to-tray turns a close into a hide, and a
; tray-resident app never exits on a close signal, so a
; longer wait would only stall Setup. If the app is still
; running after that, a second prompt offers to force it
; (taskkill /F) and the state is polled again, exiting as
; soon as the process is gone, for up to about 10 seconds.
; Each prompt appears at most once:
; a "No" aborts, and an app that survives even the force kill
; aborts with MSG_RUNNING_CLOSE_FAILED instead of being asked
; about again. The kills run through nsExec, so no console
; window flashes up. Setup continues only once APP_RUNNING
; reports the app is gone.
!macro ENSURE_NOT_RUNNING
  !insertmacro APP_RUNNING gate
  ${If} $R9 == 0
    Goto ensure_not_running_done
  ${EndIf}
  MessageBox MB_YESNO|MB_ICONQUESTION "$(MSG_RUNNING_ASK_QUIT)" IDYES ensure_graceful_close
  Abort
  ensure_graceful_close:
    ; The exit event first (fix54). EVENT_MODIFY_STATE
    ; (0x0002) is the access SetEvent needs; the handle is
    ; closed again right after the signal, as everywhere in
    ; this script. OpenEvent failing — an older app, or the
    ; app exited between the prompt and here — drops straight
    ; to the close signal below.
    ; System::Call resolves exported names literally; use OpenEventW,
    ; not the C header's encoding-neutral OpenEvent alias.
    System::Call 'kernel32::OpenEventW(i 0x0002, i 0, t "Local\VRCIgnitionExitRequest") i .r0'
    ${If} $0 == 0
      Goto ensure_close_signal
    ${EndIf}
    System::Call 'kernel32::SetEvent(i $0) i .r1'
    System::Call 'kernel32::CloseHandle(i $0)'
    ${If} $1 == 0
      Goto ensure_close_signal
    ${EndIf}
    StrCpy $9 0
  ensure_event_wait:
    !insertmacro APP_RUNNING event
    ${If} $R9 == 0
      Goto ensure_not_running_done
    ${EndIf}
    IntOp $9 $9 + 1
    ${If} $9 >= 10
      Goto ensure_close_signal
    ${EndIf}
    Sleep 500
    Goto ensure_event_wait
  ensure_close_signal:
    nsExec::Exec '"$SYSDIR\taskkill.exe" /IM "${EXE_NAME}"'
    Pop $0
    StrCpy $9 0
  ensure_graceful_wait:
    !insertmacro APP_RUNNING graceful
    ${If} $R9 == 0
      Goto ensure_not_running_done
    ${EndIf}
    IntOp $9 $9 + 1
    ${If} $9 >= 4
      Goto ensure_ask_force
    ${EndIf}
    Sleep 500
    Goto ensure_graceful_wait
  ensure_ask_force:
    MessageBox MB_YESNO|MB_ICONQUESTION "$(MSG_RUNNING_ASK_FORCE)" IDYES ensure_force_close
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_RUNNING_EXIT_FROM_TRAY)"
    Abort
  ensure_force_close:
    nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM "${EXE_NAME}"'
    Pop $0
    StrCpy $9 0
  ensure_force_wait:
    !insertmacro APP_RUNNING force
    ${If} $R9 == 0
      Goto ensure_not_running_done
    ${EndIf}
    IntOp $9 $9 + 1
    ${If} $9 >= 20
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(MSG_RUNNING_CLOSE_FAILED)"
      Abort
    ${EndIf}
    Sleep 500
    Goto ensure_force_wait
  ensure_not_running_done:
!macroend

; Update mode counterpart of ENSURE_NOT_RUNNING: the app is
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
    !insertmacro ENSURE_NOT_RUNNING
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

LangString MSG_RUNNING_ASK_QUIT ${LANG_ENGLISH} "${PRODUCT_NAME} is running. Quit it and continue?"
LangString MSG_RUNNING_ASK_QUIT ${LANG_JAPANESE} "${PRODUCT_NAME} が起動中です。終了して続けますか？"
LangString MSG_RUNNING_ASK_FORCE ${LANG_ENGLISH} "${PRODUCT_NAME} could not be closed (it may be in the tray). Force it to quit and continue?"
LangString MSG_RUNNING_ASK_FORCE ${LANG_JAPANESE} "${PRODUCT_NAME} を終了できませんでした（トレイに残っている可能性があります）。強制終了して続けますか？"
LangString MSG_RUNNING_EXIT_FROM_TRAY ${LANG_ENGLISH} "Exit ${PRODUCT_NAME} from its tray menu, then run this again."
LangString MSG_RUNNING_EXIT_FROM_TRAY ${LANG_JAPANESE} "トレイのメニューから ${PRODUCT_NAME} を終了してから、もう一度実行してください。"
LangString MSG_RUNNING_CLOSE_FAILED ${LANG_ENGLISH} "${PRODUCT_NAME} could not be closed. Exit it from its tray menu, then run this again."
LangString MSG_RUNNING_CLOSE_FAILED ${LANG_JAPANESE} "${PRODUCT_NAME} を終了できませんでした。トレイのメニューから終了してから、もう一度実行してください。"
LangString MSG_UPDATE_STILL_RUNNING ${LANG_ENGLISH} "${PRODUCT_NAME} did not exit. Close it, then run the update again."
LangString MSG_UPDATE_STILL_RUNNING ${LANG_JAPANESE} "${PRODUCT_NAME} が終了しませんでした。終了してから、もう一度更新してください。"
LangString CHOICE_INSTALLED_IN ${LANG_ENGLISH} "${PRODUCT_NAME} is already installed in:"
LangString CHOICE_INSTALLED_IN ${LANG_JAPANESE} "${PRODUCT_NAME} は次のフォルダにインストール済みです："
LangString CHOICE_REPAIR ${LANG_ENGLISH} "Repair - reinstall the program files (settings are kept)"
LangString CHOICE_REPAIR ${LANG_JAPANESE} "修復 - プログラムファイルを再インストールします（設定は保持されます）"
LangString CHOICE_UNINSTALL ${LANG_ENGLISH} "Uninstall - remove ${PRODUCT_NAME} from this computer"
LangString CHOICE_UNINSTALL ${LANG_JAPANESE} "アンインストール - ${PRODUCT_NAME} をこのコンピュータから削除します"
LangString MSG_NO_UNINSTALLER ${LANG_ENGLISH} "The uninstaller was not found in $ExistingInstallDir, so the existing install cannot be removed here. Setup will continue with an install over it."
LangString MSG_NO_UNINSTALLER ${LANG_JAPANESE} "$ExistingInstallDir にアンインストーラが見つからないため、既存のインストールをここでは削除できません。代わりに上書きインストールを続けます。"
LangString UN_KEEP_SETTINGS ${LANG_ENGLISH} "Keep settings (config.json)"
LangString UN_KEEP_SETTINGS ${LANG_JAPANESE} "設定（config.json）を残す"
LangString FINISH_RUN_TEXT ${LANG_ENGLISH} "Run ${PRODUCT_NAME}"
LangString FINISH_RUN_TEXT ${LANG_JAPANESE} "${PRODUCT_NAME} を起動する"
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

; The keep-settings page: one checkbox, checked by default.
; The uninstall section reads the choice the leave function
; stores in $KeepSettings; a silent uninstall never shows the
; page and keeps the default from un.onInit — the settings
; stay, as the old dialog's silent default also kept them.
Function un.KeepSettingsPageShow
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateCheckbox} 0 0 100% 12u "$(UN_KEEP_SETTINGS)"
  Pop $KeepSettingsCheck
  ${If} $KeepSettings == 1
    ${NSD_Check} $KeepSettingsCheck
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function un.KeepSettingsPageLeave
  ${NSD_GetState} $KeepSettingsCheck $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $KeepSettings 1
  ${Else}
    StrCpy $KeepSettings 0
  ${EndIf}
FunctionEnd

Function un.onInit
  ; Language first, so even the running-app prompt below is
  ; shown in the language the installer recorded.
  !insertmacro MUI_UNGETLANGUAGE
  ; The keep-settings default, set before anything can read
  ; it: the page below starts from it, and a silent run keeps
  ; it without ever showing the page.
  StrCpy $KeepSettings 1
  !insertmacro ENSURE_NOT_RUNNING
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
  ${OrIf} $0 == '"$INSTDIR\${EXE_NAME}" --headless'
    DeleteRegValue HKCU "${RUN_KEY}" "${PRODUCT_NAME}"
  ${EndIf}

  ; The login start itself is a per-user scheduled task of the
  ; same name (the Run value above is what versions before the
  ; task wrote). Read the task's action through PowerShell — the
  ; schtasks XML export does not fit in an NSIS string — and
  ; delete the task only when its action runs this install's
  ; exe, under the same condition as the Run value: a portable
  ; copy elsewhere registers the same task name for its own
  ; path, and its login start must survive this uninstall.
  nsExec::ExecToStack `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "[Console]::Write((Get-ScheduledTask -TaskName '${PRODUCT_NAME}' -ErrorAction SilentlyContinue).Actions.Execute)"`
  Pop $0
  Pop $1
  ${If} $1 == "$INSTDIR\${EXE_NAME}"
    nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "${PRODUCT_NAME}" /F'
    Pop $0
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "${INSTALL_KEY}"

  ; Settings live next to the exe. Whether they go with the
  ; uninstall was chosen on the page before this section ran
  ; (un.KeepSettingsPageShow); unchecked there removes exactly
  ; the files the old dialog's Yes removed.
  ${If} $KeepSettings == 0
    Delete "$INSTDIR\config.json"
    Delete "$INSTDIR\config.json.bak"
    Delete "$INSTDIR\config.json.tmp"
  ${EndIf}
  Delete "$INSTDIR\headless.log"
  Delete "$INSTDIR\headless.log.old"
  Delete "$INSTDIR\Uninstall.exe"
  ; Without /r: the folder is removed only when nothing (kept
  ; settings included) remains in it.
  RMDir "$INSTDIR"
SectionEnd
