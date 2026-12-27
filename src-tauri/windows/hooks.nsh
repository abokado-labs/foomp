; Extra steps of the Windows installer. The Store package does not use these:
; its manifest says the same things.

!macro NSIS_HOOK_POSTINSTALL
  ; "Send with Foomp" when right-clicking a file or folder.
  WriteRegStr SHCTX "Software\Classes\*\shell\Foomp" "" "Send with Foomp"
  WriteRegStr SHCTX "Software\Classes\*\shell\Foomp" "Icon" "$\"$INSTDIR\foomp.exe$\""
  WriteRegStr SHCTX "Software\Classes\*\shell\Foomp" "MultiSelectModel" "Player"
  WriteRegStr SHCTX "Software\Classes\*\shell\Foomp\command" "" "$\"$INSTDIR\foomp.exe$\" $\"%1$\""
  WriteRegStr SHCTX "Software\Classes\Directory\shell\Foomp" "" "Send with Foomp"
  WriteRegStr SHCTX "Software\Classes\Directory\shell\Foomp" "Icon" "$\"$INSTDIR\foomp.exe$\""
  WriteRegStr SHCTX "Software\Classes\Directory\shell\Foomp" "MultiSelectModel" "Player"
  WriteRegStr SHCTX "Software\Classes\Directory\shell\Foomp\command" "" "$\"$INSTDIR\foomp.exe$\" $\"%1$\""
  ; Takes any number of files at once.
  CreateShortcut "$SENDTO\Foomp.lnk" "$INSTDIR\foomp.exe"

  ; Lets other computers on the local network in. Windows asks for administrator
  ; rights, for its own tool; if the user says no, the app offers it again. An
  ; update leaves the app where it was, so the rule still holds.
  ${If} $UpdateMode <> 1
    ${IfNot} ${Silent}
      ExecWait '"$INSTDIR\foomp.exe" --allow-firewall'
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey SHCTX "Software\Classes\*\shell\Foomp"
    DeleteRegKey SHCTX "Software\Classes\Directory\shell\Foomp"
    Delete "$SENDTO\Foomp.lnk"
    ${IfNot} ${Silent}
      ExecWait '"$INSTDIR\foomp.exe" --forget-firewall'
    ${EndIf}
  ${EndIf}
!macroend
