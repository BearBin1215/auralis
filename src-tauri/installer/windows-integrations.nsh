; Open With is always available. Windows Settings controls actual defaults.
!include nsDialogs.nsh
!include LogicLib.nsh
!include FileFunc.nsh

; Overridden only by the isolated installer regression harness.
!define /ifndef AURALIS_REGISTRY_ROOT "Software"
!define AURALIS_CLASSES "${AURALIS_REGISTRY_ROOT}\Classes"
!define AURALIS_MEDIA "${AURALIS_REGISTRY_ROOT}\Clients\Media\Auralis"

Var AuralisRegisterDefaults
Var AuralisRegistrationCheckbox
Var AuralisRegistrationOption

LangString AuralisRegistrationLabel 2052 "设为默认音乐播放器(&D)"
LangString AuralisRegistrationLabel 1033 "Set as &default app"

!macro AuralisEachAudioExtension ACTION
  !insertmacro ${ACTION} "mp3"
  !insertmacro ${ACTION} "flac"
  !insertmacro ${ACTION} "wav"
  !insertmacro ${ACTION} "ogg"
  !insertmacro ${ACTION} "m4a"
  !insertmacro ${ACTION} "aac"
!macroend

!macro AuralisAssociate EXT
  WriteRegBin SHCTX "${AURALIS_CLASSES}\.${EXT}\OpenWithProgids" "${BUNDLEID}.Audio" ""
  WriteRegStr SHCTX "${AURALIS_CLASSES}\Applications\${MAINBINARYNAME}.exe\SupportedTypes" ".${EXT}" ""
!macroend

!macro AuralisCapability EXT
  WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities\FileAssociations" ".${EXT}" "${BUNDLEID}.Audio"
!macroend

!macro AuralisUnassociate EXT
  DeleteRegValue SHCTX "${AURALIS_CLASSES}\.${EXT}\OpenWithProgids" "${BUNDLEID}.Audio"
  DeleteRegKey /ifempty SHCTX "${AURALIS_CLASSES}\.${EXT}\OpenWithProgids"
  DeleteRegKey /ifempty SHCTX "${AURALIS_CLASSES}\.${EXT}"
!macroend

!macro AuralisRemoveDefaultRegistration
  DeleteRegValue SHCTX "${AURALIS_REGISTRY_ROOT}\RegisteredApplications" "Auralis"
  DeleteRegKey SHCTX "${AURALIS_MEDIA}"
  DeleteRegKey SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Music"
!macroend

!macro AuralisNotifyAssociations
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_PREINSTALL
  Call AuralisReadRegistrationChoice
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Do not replace any extension's default ProgID or UserChoice.
  WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio" "" "Auralis Audio"
  WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio\Application" "ApplicationName" "Auralis"
  WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio\Application" "ApplicationIcon" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
  WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio\DefaultIcon" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
  WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio\shell\open\command" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\"'
  WriteRegStr SHCTX "${AURALIS_CLASSES}\Applications\${MAINBINARYNAME}.exe" "FriendlyAppName" "Auralis"
  WriteRegStr SHCTX "${AURALIS_CLASSES}\Applications\${MAINBINARYNAME}.exe\shell\open\command" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\"'
  !insertmacro AuralisEachAudioExtension AuralisAssociate
  Call AuralisApplyRegistrationChoice
!macroend

; Add one checkbox to the existing finish page.
; Silent/passive updates keep the saved choice unless /REGISTERDEFAULTS=0|1 is supplied.
!macro NSIS_HOOK_PREFINISHPAGE
  !define MUI_PAGE_CUSTOMFUNCTION_SHOW AuralisFinishShow
  !define MUI_PAGE_CUSTOMFUNCTION_LEAVE AuralisFinishLeave

  Function AuralisReadRegistrationChoice
    ReadRegDWORD $AuralisRegisterDefaults SHCTX "${MANUPRODUCTKEY}" "RegisterDefaultApps"
    ${If} $AuralisRegisterDefaults != 1
      StrCpy $AuralisRegisterDefaults 0
    ${EndIf}
    ClearErrors
    ${GetOptions} $CMDLINE "/REGISTERDEFAULTS=" $AuralisRegistrationOption
    ${IfNot} ${Errors}
      ${If} $AuralisRegistrationOption == "1"
        StrCpy $AuralisRegisterDefaults 1
      ${ElseIf} $AuralisRegistrationOption == "0"
        StrCpy $AuralisRegisterDefaults 0
      ${EndIf}
    ${EndIf}
  FunctionEnd

  Function AuralisApplyRegistrationChoice
    ${If} $AuralisRegisterDefaults == 1
      WriteRegStr SHCTX "${AURALIS_REGISTRY_ROOT}\RegisteredApplications" "Auralis" "${AURALIS_MEDIA}\Capabilities"
      WriteRegStr SHCTX "${AURALIS_MEDIA}" "" "Auralis"
      WriteRegStr SHCTX "${AURALIS_MEDIA}\DefaultIcon" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
      WriteRegStr SHCTX "${AURALIS_MEDIA}\shell\open\command" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\"'
      WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities" "ApplicationName" "Auralis"
      WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities" "ApplicationDescription" "Auralis music player"
      WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities" "ApplicationIcon" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
      !insertmacro AuralisEachAudioExtension AuralisCapability
      WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities\Startmenu" "Media" "Auralis"
      WriteRegStr SHCTX "${AURALIS_MEDIA}\Capabilities\URLAssociations" "mswindowsmusic" "${BUNDLEID}.Music"
      WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Music" "" "Auralis Music Player"
      WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Music" "URL Protocol" ""
      WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Music\DefaultIcon" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
      WriteRegStr SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Music\shell\open\command" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\"'
    ${Else}
      !insertmacro AuralisRemoveDefaultRegistration
    ${EndIf}
    WriteRegDWORD SHCTX "${MANUPRODUCTKEY}" "RegisterDefaultApps" $AuralisRegisterDefaults
    !insertmacro AuralisNotifyAssociations
  FunctionEnd

  Function AuralisFinishShow
    ${NSD_CreateCheckbox} 120u 130u 195u 10u "$(AuralisRegistrationLabel)"
    Pop $AuralisRegistrationCheckbox
    SetCtlColors $AuralisRegistrationCheckbox "${MUI_TEXTCOLOR}" "${MUI_BGCOLOR}"
    ${NSD_SetState} $AuralisRegistrationCheckbox $AuralisRegisterDefaults
  FunctionEnd

  Function AuralisFinishLeave
    ${NSD_GetState} $AuralisRegistrationCheckbox $AuralisRegistrationOption
    ${If} $AuralisRegistrationOption != $AuralisRegisterDefaults
      StrCpy $AuralisRegisterDefaults $AuralisRegistrationOption
      Call AuralisApplyRegistrationChoice
    ${EndIf}
  FunctionEnd
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Tauri's delete-app-data option switches context; restore the install scope.
  !if "${INSTALLMODE}" == "both"
    ${If} $MultiUser.InstallMode == "AllUsers"
      SetShellVarContext all
    ${Else}
      SetShellVarContext current
    ${EndIf}
  !endif
  ReadRegStr $0 SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio\shell\open\command" ""
  ${If} $0 == '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\"'
    !insertmacro AuralisRemoveDefaultRegistration
    !insertmacro AuralisEachAudioExtension AuralisUnassociate
    DeleteRegKey SHCTX "${AURALIS_CLASSES}\${BUNDLEID}.Audio"
  ${EndIf}
  ReadRegStr $0 SHCTX "${AURALIS_CLASSES}\Applications\${MAINBINARYNAME}.exe\shell\open\command" ""
  ${If} $0 == '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\"'
    DeleteRegKey SHCTX "${AURALIS_CLASSES}\Applications\${MAINBINARYNAME}.exe"
  ${EndIf}
  !insertmacro AuralisNotifyAssociations
!macroend
