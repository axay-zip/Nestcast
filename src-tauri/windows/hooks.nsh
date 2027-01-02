!macro _NestCastCloseRunningApp _action
  nsExec::Exec 'cmd /C tasklist /FI "IMAGENAME eq nestcast.exe" /NH | findstr /I "nestcast.exe" >NUL'
  Pop $0
  ${If} $0 == 0
    IfSilent _nc_silent_close_${_action} _nc_prompt_close_${_action}
    _nc_prompt_close_${_action}:
      MessageBox MB_YESNO|MB_ICONQUESTION "NestCast is currently running (it may be minimized in the system tray).$\r$\n$\r$\nClose it now and continue?" IDYES _nc_do_close_${_action} IDNO _nc_abort_${_action}
    _nc_abort_${_action}:
      Abort "Operation cancelled while NestCast is running."
    _nc_silent_close_${_action}:
    _nc_do_close_${_action}:
      DetailPrint "Closing running NestCast instance..."
      nsExec::ExecToLog 'taskkill /IM nestcast.exe'
      Sleep 1000
      nsExec::ExecToLog 'taskkill /F /IM nestcast.exe'
      Sleep 500
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro _NestCastCloseRunningApp install
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro _NestCastCloseRunningApp uninstall
!macroend
