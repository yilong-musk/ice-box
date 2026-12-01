// SPDX-License-Identifier: GPL-3.0-or-later

//! Commands the shared React UI already calls. Desktop-only commands are not
//! registered; the phone transport does not invoke them.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use ice_config::{AppError, AppPaths, AppProxyMode, ErrorCode, ProxyMode, SettingsPatch};
use ice_subscription::{
    subscription_share_text, AutoUpdateInterval, RuleSetRefreshMode, SubscriptionManager,
    SubscriptionShareKind,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, Wry};
use tauri_plugin_tunnel::{ExportKind, InstalledApp, Tunnel, TunnelError};
use uuid::Uuid;

use crate::config::{self, PLATFORM};
use crate::host::{
    stopped_view, tunnel_view, ListRulesRequest, ListRulesResponse, MobileHost, NodeInfo,
    RemoveResult, RuleMutation, RuleOverview,
};
use crate::status::{StatusResponse, TunnelPhase, VpnPermission};

#[derive(Deserialize)]
pub struct TagRequest {
    pub tag: String,
}

#[derive(Deserialize)]
pub struct SetNodeFavoriteRequest {
    pub tag: String,
    pub favorite: bool,
}

#[derive(Deserialize)]
pub struct GroupSelectionRequest {
    pub group: String,
    pub member: String,
}

#[derive(Serialize)]
pub struct GroupSelectionResponse {
    /// The selected node after the pick; a main-group pick moves it.
    pub selected_tag: Option<String>,
}

#[derive(Deserialize)]
pub struct AddSubscriptionRequest {
    pub url: String,
    pub name: Option<String>,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub auto_update_interval: Option<AutoUpdateInterval>,
}

#[derive(Deserialize)]
pub struct ImportSubscriptionFileRequest {
    pub content: String,
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct IdRequest {
    pub id: Uuid,
}

#[derive(Deserialize)]
pub struct SubscriptionShareRequest {
    pub id: Uuid,
    pub kind: SubscriptionShareKind,
}

#[derive(Deserialize)]
pub struct SaveTextDocumentRequest {
    pub filename: String,
    pub content: String,
}

#[derive(Deserialize)]
pub struct ExportCoreLogRequest {
    pub filename: String,
}

#[derive(Deserialize)]
pub struct SetActiveRequest {
    pub id: Uuid,
    pub active: bool,
}

#[derive(Deserialize)]
pub struct SetProxyModeRequest {
    pub mode: ProxyMode,
}

#[derive(Deserialize)]
pub struct SetAppProxyRequest {
    pub package_name: String,
    pub mode: AppProxyMode,
}

#[derive(Deserialize)]
pub struct SetRuleDisabledRequest {
    pub fingerprint: String,
    pub disabled: bool,
}

#[derive(Deserialize)]
pub struct AddCustomRuleRequest {
    pub rule: serde_json::Value,
}

#[derive(Deserialize)]
pub struct UpdateCustomRuleRequest {
    pub fingerprint: String,
    pub rule: serde_json::Value,
}

#[derive(Deserialize)]
pub struct FingerprintRequest {
    pub fingerprint: String,
}

struct TunnelRead {
    permission: String,
    package_name: Option<String>,
}

fn map_tunnel(err: TunnelError) -> AppError {
    match err {
        TunnelError::Unavailable => AppError::new(ErrorCode::TunNotSupported, err.to_string()),
        TunnelError::Plugin(message) => AppError::new(ErrorCode::TunApplyFailed, message),
    }
}

fn lock<'a>(
    host: &'a State<'_, Mutex<MobileHost>>,
) -> Result<std::sync::MutexGuard<'a, MobileHost>, AppError> {
    host.lock()
        .map_err(|_| AppError::new(ErrorCode::LockPoisoned, "host lock poisoned"))
}

fn ready<'a>(
    app: &AppHandle,
    host: &'a State<'_, Mutex<MobileHost>>,
    tunnel: &State<'_, Tunnel<Wry>>,
) -> Result<std::sync::MutexGuard<'a, MobileHost>, AppError> {
    let mut guard = lock(host)?;
    if guard.paths_ready() {
        // A long-lived process now and then retries sets that never
        // downloaded; cached copies wait for a subscription update.
        if rule_set_check_due() {
            spawn_rule_set_refresh(app, RuleSetRefreshMode::Missing);
        }
        return Ok(guard);
    }
    let private = app
        .path()
        .app_data_dir()
        .map_err(|err| AppError::new(ErrorCode::ConfigInvalid, format!("app data dir: {err}")))?;
    let shared = match tunnel.shared_dir() {
        Ok(path) => Some(path),
        Err(TunnelError::Unavailable) => None,
        Err(err) => return Err(map_tunnel(err)),
    };
    guard.ensure_paths(AppPaths::new(private), shared)?;
    // First use in this process: download sets that have no cached copy.
    // The task waits for this guard before it reads anything.
    rule_set_check_due();
    spawn_rule_set_refresh(app, RuleSetRefreshMode::Missing);
    Ok(guard)
}

/// How often a running process retries rule-sets that have no cached copy
/// (the desktop worker uses the same tick).
const RULE_SET_CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

static LAST_RULE_SET_CHECK: Mutex<Option<Instant>> = Mutex::new(None);

/// Held for the download phase so overlapping refresh tasks never write the
/// same cache and sidecar files at once.
static RULE_SET_PASS: Mutex<()> = Mutex::new(());

/// Whether a background rule-set check is due; records the check when it is.
fn rule_set_check_due() -> bool {
    let mut last = LAST_RULE_SET_CHECK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.is_some_and(|at| at.elapsed() < RULE_SET_CHECK_EVERY) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

fn read_tunnel(tunnel: &Tunnel<Wry>) -> Result<TunnelRead, AppError> {
    match tunnel.status() {
        Ok(snapshot) => Ok(TunnelRead {
            permission: snapshot.permission,
            package_name: Some(snapshot.package_name).filter(|name| !name.is_empty()),
        }),
        Err(err) => Err(map_tunnel(err)),
    }
}

fn package_name(tunnel: &Tunnel<Wry>) -> Option<String> {
    read_tunnel(tunnel).ok().and_then(|read| read.package_name)
}

fn apply_config(host: &mut MobileHost, tunnel: &Tunnel<Wry>) -> Result<(), AppError> {
    match tunnel.status() {
        Ok(snapshot) => {
            let live = TunnelPhase::parse(&snapshot.phase).is_live();
            let package = Some(snapshot.package_name).filter(|name| !name.is_empty());
            host.rewrite_config(package.as_deref())?;
            if live {
                tunnel.reload().map_err(map_tunnel)?;
            }
            Ok(())
        }
        Err(TunnelError::Unavailable) => host.rewrite_config(None),
        Err(err) => Err(map_tunnel(err)),
    }
}

/// Download the rule-sets the active profile needs (`mode` picks which) and
/// re-apply the config when new content arrived. Failures only log: the
/// config already fell back to bundled copies.
async fn refresh_rule_sets_now(app: &AppHandle, mode: RuleSetRefreshMode) {
    let inputs = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        match ready(app, &host, &tunnel).and_then(|guard| guard.rule_set_refresh_inputs()) {
            Ok(inputs) => inputs,
            Err(err) => {
                log::warn!("rule-set refresh: {}", err.message);
                return;
            }
        }
    };
    let (sub_paths, cache_dir, urls) = inputs;
    let changed = run_blocking("rule_set_refresh", move || {
        let _pass = RULE_SET_PASS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ice_subscription::prune_rule_set_cache(
            &cache_dir,
            &urls,
            ice_subscription::RULE_SET_CACHE_MAX_IDLE,
        );
        SubscriptionManager::open(sub_paths, PLATFORM)
            .refresh_rule_sets(&cache_dir, &urls, mode)
            .iter()
            .any(|report| report.changed())
    })
    .await
    .unwrap_or(false);
    if !changed {
        return;
    }
    let host = app.state::<Mutex<MobileHost>>();
    let tunnel = app.state::<Tunnel<Wry>>();
    let Ok(mut guard) = ready(app, &host, &tunnel) else {
        return;
    };
    if let Err(err) = apply_config(&mut guard, &tunnel) {
        log::warn!("rule-set refresh: apply failed: {}", err.message);
    }
    drop(guard);
    notify(app);
}

/// [`refresh_rule_sets_now`] in the background.
fn spawn_rule_set_refresh(app: &AppHandle, mode: RuleSetRefreshMode) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { refresh_rule_sets_now(&app, mode).await });
}

fn notify(app: &AppHandle) {
    let _ = app.emit("core://status-changed", ());
    let _ = app.emit("app://state-changed", ());
}

/// Blocking IPC must not run on the UI thread. A subscription fetch holds the
/// WebView for the whole timeout and Android reports the app as not responding.
async fn run_blocking<T: Send + 'static>(
    context: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppError> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|err| AppError::new(ErrorCode::ConfigInvalid, format!("{context}: {err}")))
}

fn guidance_of(tunnel: &Tunnel<Wry>) -> Option<crate::status::DeviceGuidance> {
    let status = tunnel.device_status().ok()?;
    Some(crate::status::DeviceGuidance {
        battery_unrestricted: status.battery_unrestricted,
        private_dns_strict: status.private_dns_strict,
        always_on_vpn: status.always_on_vpn,
    })
}

#[tauri::command]
pub fn get_status(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<StatusResponse, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let (view, message, memory) = match tunnel.status() {
        Ok(snapshot) => (
            tunnel_view(&snapshot.phase, &snapshot.permission),
            snapshot.message,
            snapshot.memory_bytes,
        ),
        Err(TunnelError::Unavailable) => (stopped_view(), None, None),
        Err(TunnelError::Plugin(message)) => (tunnel_view("error", "unknown"), Some(message), None),
    };
    host.status(view, message.as_deref(), memory, guidance_of(&tunnel))
}

#[tauri::command]
pub fn start(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<(), AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let current = read_tunnel(&tunnel)?;
    if VpnPermission::parse(&current.permission) != VpnPermission::Granted {
        let permission = tunnel.prepare().map_err(map_tunnel)?;
        if permission != "granted" {
            return Err(AppError::new(
                ErrorCode::TunPermissionRequired,
                "VPN permission denied",
            ));
        }
    }
    let package = package_name(&tunnel).or(current.package_name);
    // Our own core holds the Clash API port while the tunnel is connecting,
    // connected or still disconnecting; only once it is fully down can a
    // listener there be told apart as another app's.
    let core_down = match tunnel.status() {
        Ok(snapshot) => matches!(
            TunnelPhase::parse(&snapshot.phase),
            TunnelPhase::Stopped | TunnelPhase::Error
        ),
        Err(_) => false,
    };
    if core_down {
        host.ensure_clash_api_port()?;
    }
    host.rewrite_config(package.as_deref())?;
    tunnel.start().map_err(map_tunnel)?;
    drop(host);
    notify(&app);
    Ok(())
}

#[tauri::command]
pub fn stop(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<(), AppError> {
    let host = ready(&app, &host, &tunnel)?;
    let _ = read_tunnel(&tunnel)?;
    tunnel
        .stop()
        .map_err(|err| AppError::new(ErrorCode::TunRestoreFailed, err.to_string()))?;
    drop(host);
    notify(&app);
    Ok(())
}

/// Unredacted subscription URL, or a portable sing-box document.
/// The list command keeps URLs redacted; do not log the returned text.
#[tauri::command]
pub async fn subscription_share(
    app: AppHandle,
    req: SubscriptionShareRequest,
) -> Result<String, AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.subscription_paths()?
    };
    run_blocking("subscription_share", move || {
        subscription_share_text(&paths, req.id, req.kind).map_err(AppError::from)
    })
    .await?
}

/// Copy a subscription URL or sing-box document onto the system clipboard.
/// The text is not logged and is not returned to the webview.
#[tauri::command]
pub fn copy_subscription_share(
    app: AppHandle,
    req: SubscriptionShareRequest,
) -> Result<(), AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.subscription_paths()?
    };
    let text = subscription_share_text(&paths, req.id, req.kind).map_err(AppError::from)?;
    let tunnel = app.state::<Tunnel<Wry>>();
    tunnel.copy_text(&text).map_err(map_clipboard)
}

fn map_clipboard(err: TunnelError) -> AppError {
    match &err {
        TunnelError::Plugin(message) if message.contains("clipboard unavailable") => {
            AppError::new(ErrorCode::ConfigInvalid, "clipboard unavailable")
        }
        _ => map_tunnel(err),
    }
}

const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;

/// Write `content` through the system save dialog.
/// `"cancelled"` when the dialog is dismissed. Do not log `content`.
///
/// Synchronous, like [`start`]'s VPN consent dialog: the Android activity
/// result launcher runs on the command thread.
#[tauri::command]
pub fn save_text_document(
    app: AppHandle,
    req: SaveTextDocumentRequest,
) -> Result<String, AppError> {
    if req.content.len() > MAX_EXPORT_BYTES {
        return Err(AppError::new(ErrorCode::SubIo, "export is too large"));
    }
    let filename = bounded_export_filename(&req.filename, "sing-box.json");
    let tunnel = app.state::<Tunnel<Wry>>();
    tunnel
        .save_text_document(&filename, &req.content)
        .map_err(map_tunnel)
}

/// Save the core log through the system save dialog as a `.log` text file.
/// `"cancelled"` when the dialog is dismissed. The host lock is released
/// before the dialog opens; like [`save_text_document`], the dialog runs on
/// the command thread.
#[tauri::command]
pub fn export_core_log(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: ExportCoreLogRequest,
) -> Result<String, AppError> {
    // Only the path needs the host lock; read the file after the guard drops.
    let path = ready(&app, &host, &tunnel)?.core_log_path()?;
    let content = config::core_log_export(&path, config::CORE_LOG_MAX_BYTES)
        .map_err(|err| AppError::new(ErrorCode::ConfigInvalid, format!("read core log: {err}")))?;
    // Invalid UTF-8 decodes to U+FFFD (three bytes each), so the size cap on
    // the raw log does not bound the text.
    if content.len() > MAX_EXPORT_BYTES {
        return Err(AppError::new(
            ErrorCode::SubIo,
            "core log is too large to export",
        ));
    }
    let filename = bounded_export_filename(&req.filename, "ice-box-core.log");
    tunnel
        .save_document(&filename, &content, ExportKind::Log)
        .map_err(map_tunnel)
}

/// `name` trimmed and bounded to 200 characters, or `fallback` when blank.
fn bounded_export_filename(name: &str, fallback: &str) -> String {
    let trimmed: String = name.trim().chars().take(200).collect();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

#[tauri::command]
pub fn list_subscriptions(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<Vec<serde_json::Value>, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.list_subscriptions()
}

#[tauri::command]
pub async fn add_subscription(
    app: AppHandle,
    req: AddSubscriptionRequest,
) -> Result<serde_json::Value, AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.subscription_paths()?
    };
    let url = req.url;
    let name = req.name;
    // The phone does not schedule subscription refreshes. The flags stay on
    // the request so the shared form can send them; they are not stored.
    let _ = (req.auto_update, req.auto_update_interval);
    let fetched = run_blocking("add_subscription", move || {
        SubscriptionManager::open(paths, PLATFORM).fetch_add(&url, name.as_deref(), false, None)
    })
    .await?
    .map_err(AppError::from)?;
    let host = app.state::<Mutex<MobileHost>>();
    let tunnel = app.state::<Tunnel<Wry>>();
    let mut guard = ready(&app, &host, &tunnel)?;
    let meta = guard.apply_added(fetched)?;
    apply_config(&mut guard, &tunnel)?;
    drop(guard);
    // Rule-sets follow subscription updates, in the background.
    spawn_rule_set_refresh(&app, RuleSetRefreshMode::All);
    notify(&app);
    Ok(meta)
}

#[tauri::command]
pub async fn import_subscription_file(
    app: AppHandle,
    req: ImportSubscriptionFileRequest,
) -> Result<serde_json::Value, AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.subscription_paths()?
    };
    let content = req.content;
    let name = req.name;
    let prepared = run_blocking("import_subscription_file", move || {
        SubscriptionManager::open(paths, PLATFORM)
            .prepare_file_import(&content, name.as_deref())
            .map_err(AppError::from)
    })
    .await??;
    let host = app.state::<Mutex<MobileHost>>();
    let tunnel = app.state::<Tunnel<Wry>>();
    let mut guard = ready(&app, &host, &tunnel)?;
    let meta = guard.apply_added(prepared)?;
    apply_config(&mut guard, &tunnel)?;
    drop(guard);
    // Rule-sets follow subscription updates, in the background.
    spawn_rule_set_refresh(&app, RuleSetRefreshMode::All);
    notify(&app);
    Ok(meta)
}

#[tauri::command]
pub fn remove_subscription(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: IdRequest,
) -> Result<RemoveResult, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.remove_subscription(req.id)?;
    let apply_warning = apply_config(&mut host, &tunnel).err();
    drop(host);
    notify(&app);
    Ok(RemoveResult {
        ok: true,
        apply_warning,
    })
}

#[tauri::command]
pub async fn update_subscription(
    app: AppHandle,
    req: IdRequest,
) -> Result<serde_json::Value, AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.subscription_paths()?
    };
    let id = req.id;
    let fetched = run_blocking("update_subscription", move || {
        SubscriptionManager::open(paths, PLATFORM).fetch_update(id)
    })
    .await?;
    let host = app.state::<Mutex<MobileHost>>();
    let tunnel = app.state::<Tunnel<Wry>>();
    let mut guard = ready(&app, &host, &tunnel)?;
    let meta = match fetched {
        Ok(update) => guard.apply_updated(update)?,
        Err(err) => {
            guard.note_subscription_error(id, err.ui_message())?;
            drop(guard);
            notify(&app);
            return Err(err.into());
        }
    };
    apply_config(&mut guard, &tunnel)?;
    drop(guard);
    // Rule-sets follow subscription updates, in the background.
    spawn_rule_set_refresh(&app, RuleSetRefreshMode::All);
    notify(&app);
    Ok(meta)
}

#[tauri::command]
pub fn set_active_subscription(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: SetActiveRequest,
) -> Result<serde_json::Value, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let meta = host.set_active(req.id, req.active)?;
    apply_config(&mut host, &tunnel)?;
    drop(host);
    spawn_rule_set_refresh(&app, RuleSetRefreshMode::Missing);
    notify(&app);
    Ok(meta)
}

#[tauri::command]
pub fn list_apps(tunnel: State<'_, Tunnel<Wry>>) -> Result<Vec<InstalledApp>, AppError> {
    tunnel.list_apps().map_err(map_tunnel)
}

#[tauri::command]
pub fn list_nodes(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<Vec<NodeInfo>, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    let live = tunnel
        .status()
        .ok()
        .map(|snapshot| TunnelPhase::parse(&snapshot.phase) == TunnelPhase::Connected)
        .unwrap_or(false);
    host.list_nodes(live)
}

#[tauri::command]
pub fn set_selected_node(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: TagRequest,
) -> Result<(), AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.set_selected_node(&req.tag)?;
    apply_config(&mut host, &tunnel)?;
    host.record_selected_exit(&req.tag);
    drop(host);
    notify(&app);
    Ok(())
}

/// Favorite or unfavorite a node. A UI preference: the config and tunnel are
/// not touched, so this works with the VPN stopped.
#[tauri::command]
pub fn set_node_favorite(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: SetNodeFavoriteRequest,
) -> Result<(), AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.set_node_favorite(&req.tag, req.favorite)
}

#[tauri::command]
pub fn set_group_selection(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: GroupSelectionRequest,
) -> Result<GroupSelectionResponse, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let selected_tag = host.set_group_selection(&req.group, &req.member)?;
    apply_config(&mut host, &tunnel)?;
    host.record_group_now(&req.group, &req.member);
    drop(host);
    notify(&app);
    Ok(GroupSelectionResponse { selected_tag })
}

#[tauri::command]
pub fn test_node_delay(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: TagRequest,
) -> Result<DelayTestResponse, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    let live = tunnel
        .status()
        .ok()
        .map(|snapshot| TunnelPhase::parse(&snapshot.phase) == TunnelPhase::Connected)
        .unwrap_or(false);
    let delay_ms = host.test_delay(&req.tag, live)?;
    Ok(DelayTestResponse {
        tag: req.tag,
        delay_ms,
    })
}

#[derive(Serialize)]
pub struct DelayTestResponse {
    pub tag: String,
    pub delay_ms: u32,
}

#[tauri::command]
pub fn get_traffic_snapshot(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<ice_core::TrafficSnapshot, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let live = tunnel
        .status()
        .ok()
        .map(|snapshot| TunnelPhase::parse(&snapshot.phase) == TunnelPhase::Connected)
        .unwrap_or(false);
    host.traffic_snapshot(live)
}

#[tauri::command]
pub fn get_traffic_since(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    cursor: Option<u64>,
) -> Result<ice_core::TrafficDelta, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let live = tunnel
        .status()
        .ok()
        .map(|snapshot| TunnelPhase::parse(&snapshot.phase) == TunnelPhase::Connected)
        .unwrap_or(false);
    host.traffic_since(cursor, live)
}

#[tauri::command]
pub fn get_runtime_config(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<String, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.runtime_config()
}

#[tauri::command]
pub fn get_settings(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<ice_config::AppSettings, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.settings()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    patch: SettingsPatch,
) -> Result<(), AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.save_settings(&patch)?;
    apply_config(&mut host, &tunnel)?;
    drop(host);
    notify(&app);
    Ok(())
}

#[tauri::command]
pub fn set_proxy_mode(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: SetProxyModeRequest,
) -> Result<(), AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.set_proxy_mode(req.mode)?;
    apply_config(&mut host, &tunnel)?;
    drop(host);
    notify(&app);
    Ok(())
}

#[tauri::command]
pub fn set_app_proxy(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: SetAppProxyRequest,
) -> Result<(), AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.set_app_proxy(&req.package_name, req.mode)?;
    apply_config(&mut host, &tunnel)?;
    drop(host);
    notify(&app);
    Ok(())
}

#[tauri::command]
pub fn get_rule_overview(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<RuleOverview, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.rule_overview()
}

#[tauri::command]
pub fn get_rule_set_status(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<Vec<ice_subscription::RuleSetStatus>, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.rule_set_status()
}

/// Download every rule-set the profile needs now and return the new status.
#[tauri::command]
pub async fn refresh_rule_sets(
    app: AppHandle,
) -> Result<Vec<ice_subscription::RuleSetStatus>, AppError> {
    refresh_rule_sets_now(&app, RuleSetRefreshMode::All).await;
    let host = app.state::<Mutex<MobileHost>>();
    let tunnel = app.state::<Tunnel<Wry>>();
    let guard = ready(&app, &host, &tunnel)?;
    guard.rule_set_status()
}

#[tauri::command]
pub fn list_rules(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: ListRulesRequest,
) -> Result<ListRulesResponse, AppError> {
    let host = ready(&app, &host, &tunnel)?;
    host.list_rules(&req)
}

#[tauri::command]
pub fn set_rule_disabled(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: SetRuleDisabledRequest,
) -> Result<RuleMutation, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.set_rule_disabled(&req.fingerprint, req.disabled)?;
    let apply_warning = apply_config(&mut host, &tunnel).err();
    drop(host);
    notify(&app);
    Ok(RuleMutation {
        ok: true,
        disabled: Some(req.disabled),
        fingerprint: None,
        apply_warning,
    })
}

#[tauri::command]
pub fn add_custom_rule(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: AddCustomRuleRequest,
) -> Result<RuleMutation, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let fingerprint = host.add_custom_rule(req.rule)?;
    let apply_warning = apply_config(&mut host, &tunnel).err();
    drop(host);
    notify(&app);
    Ok(RuleMutation {
        ok: true,
        disabled: None,
        fingerprint: Some(fingerprint),
        apply_warning,
    })
}

#[tauri::command]
pub fn update_custom_rule(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: UpdateCustomRuleRequest,
) -> Result<RuleMutation, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    let fingerprint = host.update_custom_rule(&req.fingerprint, req.rule)?;
    let apply_warning = apply_config(&mut host, &tunnel).err();
    drop(host);
    notify(&app);
    Ok(RuleMutation {
        ok: true,
        disabled: None,
        fingerprint: Some(fingerprint),
        apply_warning,
    })
}

#[tauri::command]
pub async fn check_app_update(
    app: AppHandle,
    req: crate::app_update::CheckAppUpdateRequest,
) -> Result<crate::app_update::CheckAppUpdateResponse, AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.app_paths()?
    };
    let background = req.background;
    let startup = req.startup;
    run_blocking("check_app_update", move || {
        crate::app_update::check_release(&paths, background, startup)
    })
    .await?
}

#[tauri::command]
pub fn record_app_update_check(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<(), AppError> {
    let guard = ready(&app, &host, &tunnel)?;
    crate::app_update::record_check(&guard.app_paths()?)
}

#[tauri::command]
pub fn open_app_download(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
) -> Result<(), AppError> {
    let guard = ready(&app, &host, &tunnel)?;
    let url = crate::app_update::cached_apk_url(&guard.app_paths()?)?;
    drop(guard);
    tunnel.open_https_url(&url).map_err(map_tunnel)
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle) -> Result<(), AppError> {
    let paths = {
        let host = app.state::<Mutex<MobileHost>>();
        let tunnel = app.state::<Tunnel<Wry>>();
        let guard = ready(&app, &host, &tunnel)?;
        guard.app_paths()?
    };
    let url = crate::app_update::cached_apk_url(&paths)?;
    let dest = crate::app_update::update_apk_path(&paths);
    let download_dest = dest.clone();
    let handle = app.clone();
    run_blocking("install_app_update", move || {
        crate::app_update::download_apk(&url, &download_dest, |downloaded, content_length| {
            let _ = handle.emit(
                "app-update://progress",
                serde_json::json!({
                    "phase": "progress",
                    "downloaded": downloaded,
                    "content_length": content_length,
                }),
            );
        })
    })
    .await??;
    let tunnel = app.state::<Tunnel<Wry>>();
    tunnel.install_local_apk(&dest).map_err(|err| {
        log::warn!("apk install handoff failed: {err}");
        AppError::with_code(ErrorCode::UpdateInstallFailed, "update install failed")
    })
}

#[tauri::command]
pub fn request_battery_exemption(tunnel: State<'_, Tunnel<Wry>>) -> Result<(), AppError> {
    tunnel.request_battery_exemption().map_err(map_tunnel)
}

#[tauri::command]
pub fn open_network_settings(tunnel: State<'_, Tunnel<Wry>>) -> Result<(), AppError> {
    tunnel.open_network_settings().map_err(map_tunnel)
}

#[tauri::command]
pub fn open_vpn_settings(tunnel: State<'_, Tunnel<Wry>>) -> Result<(), AppError> {
    tunnel.open_vpn_settings().map_err(map_tunnel)
}

/// Open the project repository in the system browser.
#[tauri::command]
pub fn open_project_page(tunnel: State<'_, Tunnel<Wry>>) -> Result<(), AppError> {
    tunnel.open_project_page().map_err(map_tunnel)
}

#[tauri::command]
pub fn remove_custom_rule(
    app: AppHandle,
    host: State<'_, Mutex<MobileHost>>,
    tunnel: State<'_, Tunnel<Wry>>,
    req: FingerprintRequest,
) -> Result<RuleMutation, AppError> {
    let mut host = ready(&app, &host, &tunnel)?;
    host.remove_custom_rule(&req.fingerprint)?;
    let apply_warning = apply_config(&mut host, &tunnel).err();
    drop(host);
    notify(&app);
    Ok(RuleMutation {
        ok: true,
        disabled: None,
        fingerprint: None,
        apply_warning,
    })
}
