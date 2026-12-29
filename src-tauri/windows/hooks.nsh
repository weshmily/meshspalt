; MeshSplat NSIS 安装钩子（Tauri bundle.windows.nsis.installerHooks）
; 安装包里只带预压缩的 engines.7z 和 7zr.exe；POSTINSTALL 阶段解压到 $INSTDIR\engines，
; PREUNINSTALL 阶段整目录删除（解压出来的文件不在 NSIS 卸载清单里）。
; 由 packaging\pack-engines.ps1 生成 engines.7z，NSIS 以 compression=none 打包以避开 2 GB 上限。
!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "解压训练引擎（约 4.6 GB，需要 1-3 分钟）..."
  ; 归档顶层就是 engines/ 目录，所以解压到 $INSTDIR，落点即 $INSTDIR\engines
  nsExec::ExecToLog '"$INSTDIR\7zr.exe" x "$INSTDIR\engines.7z" -o"$INSTDIR" -y -bso0 -bsp0'
  Pop $0
  StrCmp $0 "0" ms_engines_extract_ok
    MessageBox MB_ICONSTOP "MeshSplat: 解压训练引擎失败（7zr 退出码 $0）。请确认磁盘剩余空间至少 8 GB 且安装目录可写，然后重新安装。"
    Abort
  ms_engines_extract_ok:
  Delete "$INSTDIR\engines.7z"
  Delete "$INSTDIR\7zr.exe"
  DetailPrint "训练引擎解压完成"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "移除训练引擎..."
  RMDir /r "$INSTDIR\engines"
!macroend