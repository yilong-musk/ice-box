; SPDX-License-Identifier: GPL-3.0-or-later

; Traditional Chinese installer messages. The product name is resolved at
; compile time from the NSIS ${PRODUCTNAME} define (set by tauri from
; tauri.conf.json > productName), so no runtime placeholder substitution
; is involved.

LangString addOrReinstall ${LANG_TRADCHINESE} "新增/重新安裝元件"
LangString alreadyInstalled ${LANG_TRADCHINESE} "已安裝"
LangString alreadyInstalledLong ${LANG_TRADCHINESE} "${PRODUCTNAME} ${VERSION} 已經安裝。選擇要執行的操作後按下一步繼續。"
LangString appRunning ${LANG_TRADCHINESE} "${PRODUCTNAME} 正在執行！請先關閉後再試一次。"
LangString appRunningOkKill ${LANG_TRADCHINESE} "${PRODUCTNAME} 正在執行！$\n按確定以結束它"
LangString chooseMaintenanceOption ${LANG_TRADCHINESE} "選擇要執行的維護操作。"
LangString choowHowToInstall ${LANG_TRADCHINESE} "選擇安裝 ${PRODUCTNAME} 的方式。"
LangString createDesktop ${LANG_TRADCHINESE} "建立桌面捷徑"
LangString dontUninstall ${LANG_TRADCHINESE} "不要解除安裝"
LangString dontUninstallDowngrade ${LANG_TRADCHINESE} "不要解除安裝（此安裝程式已停用不解除安裝就降級的選項）"
LangString failedToKillApp ${LANG_TRADCHINESE} "無法結束 ${PRODUCTNAME}。請關閉後再試一次。"
LangString installingWebview2 ${LANG_TRADCHINESE} "正在安裝 WebView2..."
LangString newerVersionInstalled ${LANG_TRADCHINESE} "已安裝較新版本的 ${PRODUCTNAME}！不建議安裝舊版。若確定要安裝此舊版，建議先解除安裝目前版本。選擇要執行的操作後按下一步繼續。"
LangString older ${LANG_TRADCHINESE} "較舊"
LangString olderOrUnknownVersionInstalled ${LANG_TRADCHINESE} "系統已安裝版本 $R4 的 ${PRODUCTNAME}。建議先解除安裝目前版本再安裝。選擇要執行的操作後按下一步繼續。"
LangString silentDowngrades ${LANG_TRADCHINESE} "此安裝程式已停用降級，無法進行無提示安裝，請改用圖形介面安裝程式。$\n"
LangString unableToUninstall ${LANG_TRADCHINESE} "無法解除安裝！"
LangString uninstallApp ${LANG_TRADCHINESE} "解除安裝 ${PRODUCTNAME}"
LangString uninstallBeforeInstalling ${LANG_TRADCHINESE} "安裝前先解除安裝"
LangString unknown ${LANG_TRADCHINESE} "未知"
LangString webview2AbortError ${LANG_TRADCHINESE} "無法安裝 WebView2！缺少它就無法執行此應用程式。請嘗試重新啟動安裝程式。"
LangString webview2DownloadError ${LANG_TRADCHINESE} "錯誤：下載 WebView2 失敗 - $0"
LangString webview2DownloadSuccess ${LANG_TRADCHINESE} "WebView2 啟動載入器下載成功"
LangString webview2Downloading ${LANG_TRADCHINESE} "正在下載 WebView2 啟動載入器..."
LangString webview2InstallError ${LANG_TRADCHINESE} "錯誤：安裝 WebView2 失敗，結束碼 $1"
LangString webview2InstallSuccess ${LANG_TRADCHINESE} "WebView2 安裝成功"
LangString deleteAppData ${LANG_TRADCHINESE} "刪除應用程式資料"
LangString chooseHowToInstall ${LANG_TRADCHINESE} "選擇安裝 ${PRODUCTNAME} 的方式。"
LangString noPermissionToCloseApp ${LANG_TRADCHINESE} "權限不足，無法關閉 ${PRODUCTNAME}，請手動關閉後再試。"
