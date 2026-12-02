// SPDX-License-Identifier: GPL-3.0-or-later

//! In-app update checks and installation.
//!
//! Integrity is minisign via `tauri-plugin-updater`. Apple / Authenticode
//! signing is not required. Prompt throttle and skipped-version state live in
//! `update-check.json`, not `settings.json`.

use crate::orchestrate::current_settings;
use crate::shutdown::graceful_stop_for_update;
use crate::AppState;
use ice_config::{is_loopback_host, write_json_atomic, AppError, AppSettings, ErrorCode};
use ice_core::CoreStatus;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration as StdDuration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;
use time::{Duration, OffsetDateTime};
use url::Url;

/// In-session background checks repeat at most once per this interval after a
/// successful background round-trip, or after the UI exhausts its failure
/// retries and records `last_check_at`. Manual Settings checks never write that
/// timestamp. The launch round (`startup: true`) is exempt, so every app start
/// reaches GitHub; in-session retries happen before that write.
pub const CHECK_INTERVAL: Duration = Duration::hours(24);

pub const ERR_UPDATE_CHECK_FAILED: ErrorCode = ErrorCode::UpdateCheckFailed;
pub const ERR_UPDATE_FEED_UNAVAILABLE: ErrorCode = ErrorCode::UpdateFeedUnavailable;
pub const ERR_UPDATE_INSTALL_FAILED: ErrorCode = ErrorCode::UpdateInstallFailed;
pub const ERR_UPDATE_DISABLED: ErrorCode = ErrorCode::UpdateDisabled;
pub const UPDATE_PROGRESS_EVENT: &str = "app-update://progress";

const RELEASES_BASE_URL: &str = "https://github.com/yilong-musk/ice-box/releases";

static UPDATE_INSTALLING: AtomicBool = AtomicBool::new(false);

/// True while an update is being applied so `ExitRequested` can let the
/// Windows installer take over instead of `prevent_exit()`.
pub fn update_installing() -> bool {
    UPDATE_INSTALLING.load(Ordering::SeqCst)
}

/// Whether this runtime supports in-place updater replacement.
///
/// Although `tauri-plugin-updater` supports `.deb` installs, our release
/// manifest (`latest.json`) currently publishes `linux-x86_64` /
/// `linux-aarch64` entries pointing to AppImages only. In-app installation is
/// therefore restricted to AppImage installs; `.deb` and other system-package
/// installs still check `latest.json` for newer versions and then open the
/// GitHub Release download page in the browser.
pub fn in_app_update_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        let current_exe = std::env::current_exe().ok();
        in_app_update_supported_with(
            tauri::utils::platform::bundle_type(),
            std::env::var_os("APPIMAGE").as_deref(),
            std::env::var_os("APPDIR").as_deref(),
            current_exe.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

#[cfg(any(target_os = "linux", test))]
fn in_app_update_supported_with(
    bundle_type: Option<tauri::utils::config::BundleType>,
    appimage_env: Option<&std::ffi::OsStr>,
    appdir_env: Option<&std::ffi::OsStr>,
    current_exe: Option<&std::path::Path>,
) -> bool {
    match bundle_type {
        Some(tauri::utils::config::BundleType::AppImage) => true,
        Some(_) => false,
        None => current_exe.is_some_and(|exe| {
            crate::autostart::appimage_path_for_exe(appimage_env, appdir_env, exe).is_some()
        }),
    }
}

/// GitHub Releases URL opened when in-app installation is not supported.
pub fn release_download_url(available_version: Option<&str>) -> String {
    match available_version
        .map(normalize_version)
        .filter(|v| !v.is_empty())
    {
        Some(version) => format!("{RELEASES_BASE_URL}/tag/v{version}"),
        None => format!("{RELEASES_BASE_URL}/latest"),
    }
}

/// Persisted check / last-known-available state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckState {
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_check_at: Option<OffsetDateTime>,
    /// Legacy field from the dialog-prompt design; ignored by current UI.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_prompt_at: Option<OffsetDateTime>,
    /// Legacy field from the dialog-prompt design; ignored by current UI.
    #[serde(default)]
    pub skipped_version: Option<String>,
    #[serde(default)]
    pub available_version: Option<String>,
    #[serde(default)]
    pub available_notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CheckAppUpdateRequest {
    #[serde(default)]
    pub background: bool,
    /// Launch round: the first check after app start. Exempt from the 24h
    /// cooldown. In-session rounds leave it false and wait out the cooldown.
    #[serde(default)]
    pub startup: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckAppUpdateResponse {
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub skipped: bool,
    pub should_prompt: bool,
}

#[derive(Debug, Deserialize)]
pub struct SkipAppUpdateRequest {
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgressPayload {
    pub phase: String,
    pub downloaded: u64,
    pub content_length: Option<u64>,
}

fn empty_response() -> CheckAppUpdateResponse {
    CheckAppUpdateResponse {
        available: false,
        version: None,
        notes: None,
        skipped: false,
        should_prompt: false,
    }
}

/// Last GitHub result, used when an in-session background check is still
/// inside the 24h cooldown. Cached `available_version` is only surfaced when it
/// is strictly newer than the running build so a post-install launch does not
/// re-offer the version already installed.
pub fn cached_check_response(
    state: &UpdateCheckState,
    installed_version: &str,
) -> CheckAppUpdateResponse {
    match state.available_version.as_deref() {
        Some(version) if is_newer_version(version, installed_version) => CheckAppUpdateResponse {
            available: true,
            version: Some(normalize_version(version).to_string()),
            notes: state.available_notes.clone(),
            skipped: false,
            should_prompt: false,
        },
        _ => empty_response(),
    }
}

/// Strip a leading `v` so `v0.1.6` and `0.1.6` compare equal.
pub fn normalize_version(version: &str) -> &str {
    let version = version.trim();
    version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version)
}

/// True when `available` is a strictly newer dotted version than `installed`.
/// Pre-release / build suffixes (`-beta`, `+meta`) are ignored. Unparseable
/// values are treated as not newer so a stale cache cannot force a prompt.
pub fn is_newer_version(available: &str, installed: &str) -> bool {
    match (
        parse_version_nums(normalize_version(available)),
        parse_version_nums(normalize_version(installed)),
    ) {
        (Some(available), Some(installed)) => available > installed,
        _ => false,
    }
}

fn parse_version_nums(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    Some((major, minor, patch))
}

fn installed_app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn load_update_check_state(path: &std::path::Path) -> UpdateCheckState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_update_check_state(
    path: &std::path::Path,
    state: &UpdateCheckState,
) -> Result<(), AppError> {
    write_json_atomic(path, state).map_err(|err| {
        AppError::with_code(
            ERR_UPDATE_CHECK_FAILED,
            format!("write update-check.json: {err}"),
        )
    })
}

/// True when a background check may reach GitHub. The launch round always may;
/// in-session rounds wait out `CHECK_INTERVAL` from `last_check_at`.
pub fn check_is_due(state: &UpdateCheckState, now: OffsetDateTime, startup: bool) -> bool {
    if startup {
        return true;
    }
    match state.last_check_at {
        None => true,
        Some(at) => now - at >= CHECK_INTERVAL,
    }
}

/// HTTP proxy URL for the updater when the mixed inbound is reachable.
pub fn updater_proxy_url(settings: &AppSettings, core_running: bool) -> Option<Url> {
    if !core_running {
        return None;
    }
    let host = if is_loopback_host(&settings.mixed_listen) {
        settings.mixed_listen.as_str()
    } else {
        // `allow_lan` binds 0.0.0.0; Mixed is still reachable on loopback.
        "127.0.0.1"
    };
    format!("http://{host}:{}", settings.mixed_port)
        .parse()
        .ok()
}

fn core_is_running(state: &AppState) -> bool {
    state.core_snapshot.load().state.status == CoreStatus::Running
}

fn map_updater_err(code: ErrorCode, err: tauri_plugin_updater::Error) -> AppError {
    AppError::new(code, err.to_string())
}

/// `ReleaseNotFound` is a missing `latest.json` (typical before the first
/// updater-capable GitHub Release), not a Mixed-proxy connectivity failure.
pub fn check_error_code(err: &tauri_plugin_updater::Error) -> ErrorCode {
    match err {
        tauri_plugin_updater::Error::ReleaseNotFound => ERR_UPDATE_FEED_UNAVAILABLE,
        _ => ERR_UPDATE_CHECK_FAILED,
    }
}

fn map_check_err(err: tauri_plugin_updater::Error) -> AppError {
    AppError::new(check_error_code(&err), err.to_string())
}

fn build_updater(
    app: &AppHandle,
    proxy: Option<Url>,
) -> Result<tauri_plugin_updater::Updater, AppError> {
    let mut builder = app.updater_builder().timeout(StdDuration::from_secs(30));
    builder = if let Some(proxy) = proxy {
        builder.proxy(proxy)
    } else {
        builder.no_proxy()
    };
    #[cfg(windows)]
    {
        let handle = app.clone();
        builder = builder.on_before_exit(move || {
            UPDATE_INSTALLING.store(true, Ordering::SeqCst);
            if let Err(err) = stop_for_update(&handle) {
                tracing::error!(error = %err, "updater on_before_exit: stop failed");
            }
        });
    }
    builder
        .build()
        .map_err(|err| map_updater_err(ERR_UPDATE_CHECK_FAILED, err))
}

/// Record the running install directory in the key the NSIS template reads
/// before choosing its default.
///
/// The installer cannot see where the app it replaces actually lives: it reads
/// `HKCU\Software\<manufacturer>\<productName>`, which only matches when the
/// release's identity matches the installed one (0.4.2 moved it). Writing the
/// running directory first makes the update land on the copy that launched it,
/// whatever the publisher or product name says. Best effort: a failure only
/// restores the old "install beside it" behaviour.
#[cfg(windows)]
fn record_install_dir() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    /// Install directory key the NSIS template reads (`manufacturer` =
    /// `bundle.publisher`); see `nsis/installer-hooks.nsh`.
    const KEY: &str = r"Software\ice-box\ice-box";

    /// NUL-terminated UTF-16, the encoding every `W` registry API expects.
    fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let subkey = wide(std::ffi::OsStr::new(KEY));
    // An empty name writes the key's default value.
    let name = [0u16];
    let data = wide(dir.as_os_str());

    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: `subkey` is NUL-terminated, `key` is one writable handle slot,
    // and the optional class, security, and disposition pointers are null.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        tracing::warn!(
            error = status,
            "updater: cannot open the install directory key"
        );
        return;
    }
    // SAFETY: `key` is open, `name` is NUL-terminated, and `data` outlives
    // the call.
    let status = unsafe {
        RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast::<u8>(),
            (data.len() * std::mem::size_of::<u16>()) as u32,
        )
    };
    // SAFETY: `key` came from `RegCreateKeyExW` and is closed exactly once.
    unsafe { RegCloseKey(key) };
    if status != ERROR_SUCCESS {
        tracing::warn!(
            error = status,
            "updater: cannot record the install directory"
        );
    }
}

fn stop_for_update(app: &AppHandle) -> Result<(), AppError> {
    let Some(state) = app.try_state::<AppState>() else {
        return Ok(());
    };
    let host = crate::app_host::tauri_host(app);
    let binary = crate::application::binary_for(&host).unwrap_or_default();
    let _pause = state.workers.pause();
    graceful_stop_for_update(state.inner(), binary)
}

#[tauri::command]
pub async fn check_app_update(
    app: AppHandle,
    req: CheckAppUpdateRequest,
) -> Result<CheckAppUpdateResponse, AppError> {
    let (settings, paths, core_running) = {
        let state = app.state::<AppState>();
        let settings = current_settings(&state.paths).unwrap_or_default();
        if req.background && !settings.check_app_updates {
            return Ok(empty_response());
        }
        (
            settings,
            state.paths.clone(),
            core_is_running(state.inner()),
        )
    };

    let mut disk = load_update_check_state(&paths.update_check());
    let installed = installed_app_version();
    // debug / tauri dev: never hit GitHub in the background; still surface a
    // previously cached available version so the sidebar indicator can show.
    if cfg!(debug_assertions) && req.background {
        return Ok(cached_check_response(&disk, installed));
    }

    let now = OffsetDateTime::now_utc();
    if req.background && !check_is_due(&disk, now, req.startup) {
        return Ok(cached_check_response(&disk, installed));
    }

    let proxy = updater_proxy_url(&settings, core_running);
    let updater = match build_updater(&app, proxy) {
        Ok(updater) => updater,
        Err(err) => {
            tracing::warn!(
                background = req.background,
                error = %err,
                "app-update check failed; last_check_at unchanged"
            );
            return Err(err);
        }
    };
    let found = match updater.check().await {
        Ok(found) => found,
        Err(err) => {
            // In-session retries do not write `last_check_at`. Exhausted
            // retries persist it via `record_app_update_check`.
            tracing::warn!(
                background = req.background,
                error = %err,
                "app-update check failed; last_check_at unchanged"
            );
            return Err(map_check_err(err));
        }
    };

    let available = found
        .as_ref()
        .map(|update| (update.version.clone(), update.body.clone()));
    record_successful_check(&mut disk, now, req.background, available.clone());
    save_update_check_state(&paths.update_check(), &disk)?;

    let Some((version, notes)) = available else {
        return Ok(empty_response());
    };

    Ok(CheckAppUpdateResponse {
        available: true,
        notes,
        version: Some(version),
        skipped: false,
        should_prompt: false,
    })
}

/// Persist availability after a successful GitHub round-trip. Only background
/// rounds advance `last_check_at`; manual Settings checks leave the cooldown
/// clock alone so they cannot postpone the next in-session automatic check.
fn record_successful_check(
    disk: &mut UpdateCheckState,
    now: OffsetDateTime,
    background: bool,
    available: Option<(String, Option<String>)>,
) {
    if background {
        disk.last_check_at = Some(now);
    }
    match available {
        Some((version, notes)) => {
            disk.available_version = Some(version);
            disk.available_notes = notes;
        }
        None => {
            disk.available_version = None;
            disk.available_notes = None;
        }
    }
}

pub fn touch_last_check_at(path: &std::path::Path, now: OffsetDateTime) -> Result<(), AppError> {
    let mut disk = load_update_check_state(path);
    disk.last_check_at = Some(now);
    save_update_check_state(path, &disk)
}

#[tauri::command]
pub async fn record_update_prompt(app: AppHandle) -> Result<(), AppError> {
    let paths = app.state::<AppState>().paths.clone();
    let mut disk = load_update_check_state(&paths.update_check());
    disk.last_prompt_at = Some(OffsetDateTime::now_utc());
    save_update_check_state(&paths.update_check(), &disk)
}

/// Persist `last_check_at` after the background retry ladder is exhausted so
/// the in-session 24h cooldown applies even when GitHub was never reached.
/// The next launch still performs its own check round.
#[tauri::command]
pub async fn record_app_update_check(app: AppHandle) -> Result<(), AppError> {
    let paths = app.state::<AppState>().paths.clone();
    touch_last_check_at(&paths.update_check(), OffsetDateTime::now_utc())
}

#[tauri::command]
pub async fn skip_app_update(app: AppHandle, req: SkipAppUpdateRequest) -> Result<(), AppError> {
    let version = normalize_version(&req.version).to_string();
    if version.is_empty() {
        return Err(AppError::with_code(
            ERR_UPDATE_CHECK_FAILED,
            "skip_app_update requires a version",
        ));
    }
    let paths = app.state::<AppState>().paths.clone();
    let mut disk = load_update_check_state(&paths.update_check());
    disk.skipped_version = Some(version);
    disk.last_prompt_at = Some(OffsetDateTime::now_utc());
    save_update_check_state(&paths.update_check(), &disk)
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle) -> Result<(), AppError> {
    if cfg!(debug_assertions) {
        return Err(AppError::with_code(
            ERR_UPDATE_DISABLED,
            "app updates cannot be installed from a debug / tauri dev build",
        ));
    }
    if !in_app_update_supported() {
        return Err(AppError::with_code(
            ERR_UPDATE_DISABLED,
            "in-app updates are only supported for AppImage builds on Linux; download the package from GitHub Releases",
        ));
    }

    let (settings, core_running) = {
        let state = app.state::<AppState>();
        (
            current_settings(&state.paths).unwrap_or_default(),
            core_is_running(state.inner()),
        )
    };
    let proxy = updater_proxy_url(&settings, core_running);
    let updater = build_updater(&app, proxy)?;
    let update = updater
        .check()
        .await
        .map_err(|err| map_updater_err(ERR_UPDATE_INSTALL_FAILED, err))?
        .ok_or_else(|| AppError::with_code(ERR_UPDATE_INSTALL_FAILED, "no update is available"))?;

    let handle = app.clone();
    let mut downloaded: u64 = 0;
    let bytes = update
        .download(
            move |chunk, content_length| {
                downloaded = downloaded.saturating_add(chunk as u64);
                let _ = handle.emit(
                    UPDATE_PROGRESS_EVENT,
                    UpdateProgressPayload {
                        phase: "progress".into(),
                        downloaded,
                        content_length,
                    },
                );
            },
            || {},
        )
        .await
        .map_err(|err| map_updater_err(ERR_UPDATE_INSTALL_FAILED, err))?;

    // Retain the pause through installation; an install failure drops it and
    // resumes the existing workers, while a successful restart cancels them.
    let workers = app.state::<AppState>().workers.clone();
    let _pause = workers.pause();
    UPDATE_INSTALLING.store(true, Ordering::SeqCst);
    #[cfg(windows)]
    record_install_dir();
    if let Err(err) = stop_for_update(&app) {
        UPDATE_INSTALLING.store(false, Ordering::SeqCst);
        return Err(err);
    }

    if let Err(err) = update.install(bytes) {
        UPDATE_INSTALLING.store(false, Ordering::SeqCst);
        if let Some(state) = app.try_state::<AppState>() {
            crate::shutdown::clear_shutdown_request(state.inner());
        }
        return Err(map_updater_err(ERR_UPDATE_INSTALL_FAILED, err));
    }

    // Windows: `install` runs `on_before_exit`, launches NSIS (forwarding its
    // internal `current_exe_args` via `/ARGS`), and exits directly via
    // `std::process::exit(0)`. macOS / Linux AppImage replace the
    // bundle/AppImage in-place and need an explicit relaunch, where we release
    // `instance.lock` first and strip `--autostart` from the relaunch args.
    #[cfg(not(windows))]
    {
        if let Some(mcp) = app.try_state::<crate::mcp::McpService>() {
            mcp.shutdown();
        }
        if let Some(state) = app.try_state::<AppState>() {
            state.workers.shutdown(StdDuration::from_millis(500));
            // Drop the lock fd before spawning the replacement binary so it
            // cannot see `InstanceLock::Secondary` and exit immediately.
            state.release_instance_lock();
        }
        let restart_env = restart_env_without_autostart(app.env());
        let restart_handle = app.clone();
        let fallback_env = restart_env.clone();
        if app
            .run_on_main_thread(move || {
                restart_handle.cleanup_before_exit();
                tauri::process::restart(&restart_env);
            })
            .is_ok()
        {
            loop {
                std::thread::sleep(StdDuration::MAX);
            }
        }
        app.cleanup_before_exit();
        tauri::process::restart(&fallback_env);
    }
    #[cfg(windows)]
    {
        Ok(())
    }
}

/// Remove `--autostart` from non-Windows relaunch arguments so a user-initiated
/// update from a macOS / Linux login-item session opens the window instead of
/// staying hidden in the tray. Preserves `argv[0]`. (On Windows,
/// `tauri-plugin-updater` forwards its internal `current_exe_args` to NSIS.)
#[cfg(any(not(windows), test))]
fn restart_env_without_autostart(mut env: tauri::Env) -> tauri::Env {
    let autostart = std::ffi::OsStr::new(crate::autostart::AUTOSTART_FLAG);
    let mut iter = env.args_os.into_iter();
    let mut filtered = Vec::new();
    if let Some(program) = iter.next() {
        filtered.push(program);
    }
    filtered.extend(iter.filter(|arg| arg.as_os_str() != autostart));
    env.args_os = filtered;
    env
}

/// Open the GitHub Release page for the latest (or cached available) version
/// in the system browser. Used on Linux `.deb` and other non-AppImage installs,
/// where `latest.json` does not publish a package artifact for in-app install.
#[tauri::command]
pub async fn open_app_download(app: AppHandle) -> Result<(), AppError> {
    use tauri_plugin_opener::OpenerExt;

    let paths = app.state::<AppState>().paths.clone();
    let disk = load_update_check_state(&paths.update_check());
    let version = disk
        .available_version
        .as_deref()
        .filter(|v| is_newer_version(v, installed_app_version()));
    let url = release_download_url(version);
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|err| AppError::with_code(ERR_UPDATE_INSTALL_FAILED, err.to_string()))
}

/// Persist-only when the user flipped the auto-check switch and nothing else.
#[cfg(test)]
use ice_runtime::application::only_check_app_updates_changed;

#[cfg(test)]
mod tests {
    use super::*;
    use ice_config::AppPaths;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_paths(label: &str) -> AppPaths {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-update-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = AppPaths::new(&dir);
        paths.ensure_dirs().unwrap();
        paths
    }

    #[test]
    fn normalize_version_strips_v_prefix() {
        assert_eq!(normalize_version("v0.1.6"), "0.1.6");
        assert_eq!(normalize_version("0.1.6"), "0.1.6");
        assert_eq!(normalize_version(" V0.1.6 "), "0.1.6");
    }

    #[test]
    fn cached_check_response_surfaces_last_available_version() {
        assert!(!cached_check_response(&UpdateCheckState::default(), "0.1.5").available);
        let state = UpdateCheckState {
            available_version: Some(" v0.1.6 ".into()),
            available_notes: Some("fixes".into()),
            ..UpdateCheckState::default()
        };
        let response = cached_check_response(&state, "0.1.5");
        assert!(response.available);
        assert_eq!(response.version.as_deref(), Some("0.1.6"));
        assert_eq!(response.notes.as_deref(), Some("fixes"));
        assert!(!response.should_prompt);
    }

    #[test]
    fn cached_check_response_ignores_installed_or_older_version() {
        let same = UpdateCheckState {
            available_version: Some("v0.1.5".into()),
            available_notes: Some("already installed".into()),
            ..UpdateCheckState::default()
        };
        assert!(!cached_check_response(&same, "0.1.5").available);
        let older = UpdateCheckState {
            available_version: Some("0.1.4".into()),
            ..UpdateCheckState::default()
        };
        assert!(!cached_check_response(&older, "0.1.5").available);
        assert!(cached_check_response(&older, "0.1.3").available);
    }

    #[test]
    fn is_newer_version_compares_dotted_triples() {
        assert!(is_newer_version("0.1.6", "0.1.5"));
        assert!(is_newer_version("v0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.5", "0.1.5"));
        assert!(!is_newer_version("0.1.5", "0.1.6"));
        assert!(!is_newer_version("not-a-version", "0.1.5"));
    }

    #[test]
    fn check_is_due_matches_24h() {
        let now = OffsetDateTime::now_utc();
        assert!(check_is_due(&UpdateCheckState::default(), now, false));
        let recent = UpdateCheckState {
            last_check_at: Some(now - Duration::hours(1)),
            ..UpdateCheckState::default()
        };
        assert!(!check_is_due(&recent, now, false));
        let old = UpdateCheckState {
            last_check_at: Some(now - Duration::hours(25)),
            ..UpdateCheckState::default()
        };
        assert!(check_is_due(&old, now, false));

        // Boundary RFC 3339 timestamps in `update-check.json` must not overflow
        // `Date::MAX` when checking the 24h cooldown, and legacy chrono strings
        // (`+00:00`, `Z`, `null`, omitted) must deserialize cleanly.
        let far_future: UpdateCheckState = serde_json::from_str(
            r#"{"last_check_at":"9999-12-31T23:59:59.999999999Z","last_prompt_at":"2026-11-17T14:29:12.123456+00:00"}"#,
        )
        .unwrap();
        assert!(!check_is_due(&far_future, now, false));
        assert!(far_future.last_prompt_at.is_some());
        let empty: UpdateCheckState = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, UpdateCheckState::default());
    }

    #[test]
    fn startup_check_ignores_the_cooldown() {
        let now = OffsetDateTime::now_utc();
        let recent = UpdateCheckState {
            last_check_at: Some(now),
            ..UpdateCheckState::default()
        };
        assert!(!check_is_due(&recent, now, false));
        assert!(check_is_due(&recent, now, true));
        assert!(check_is_due(&recent, now + Duration::minutes(1), true));
    }

    #[test]
    fn check_request_defaults_to_an_in_session_round() {
        let launch: CheckAppUpdateRequest =
            serde_json::from_str(r#"{"background":true,"startup":true}"#).unwrap();
        assert!(launch.background);
        assert!(launch.startup);
        let in_session: CheckAppUpdateRequest =
            serde_json::from_str(r#"{"background":true}"#).unwrap();
        assert!(in_session.background);
        assert!(!in_session.startup);
        let manual: CheckAppUpdateRequest = serde_json::from_str("{}").unwrap();
        assert!(!manual.background);
        assert!(!manual.startup);
    }

    #[test]
    fn updater_proxy_url_only_when_core_running() {
        let settings = AppSettings::default();
        assert!(updater_proxy_url(&settings, false).is_none());
        let url = updater_proxy_url(&settings, true).expect("loopback mixed");
        assert_eq!(url.as_str(), "http://127.0.0.1:17890/");
    }

    #[test]
    fn updater_proxy_url_uses_loopback_when_allow_lan_binds_all() {
        let settings = AppSettings {
            mixed_listen: "0.0.0.0".into(),
            mixed_port: 18080,
            allow_lan: true,
            ..AppSettings::default()
        };
        let url = updater_proxy_url(&settings, true).expect("lan mixed");
        assert_eq!(url.as_str(), "http://127.0.0.1:18080/");
    }

    #[test]
    fn available_version_round_trip_on_disk() {
        let paths = temp_paths("available");
        let state = UpdateCheckState {
            available_version: Some("0.1.6".into()),
            available_notes: Some("fixes".into()),
            ..UpdateCheckState::default()
        };
        save_update_check_state(&paths.update_check(), &state).unwrap();
        let loaded = load_update_check_state(&paths.update_check());
        assert_eq!(loaded.available_version.as_deref(), Some("0.1.6"));
        assert_eq!(loaded.available_notes.as_deref(), Some("fixes"));
        let _ = std::fs::remove_dir_all(paths.root());
    }

    #[test]
    fn touch_last_check_at_starts_cooldown_without_clearing_available() {
        let paths = temp_paths("touch-check");
        let state = UpdateCheckState {
            available_version: Some("0.1.8".into()),
            available_notes: Some("fixes".into()),
            ..UpdateCheckState::default()
        };
        save_update_check_state(&paths.update_check(), &state).unwrap();
        let now = OffsetDateTime::now_utc();
        touch_last_check_at(&paths.update_check(), now).unwrap();
        let loaded = load_update_check_state(&paths.update_check());
        assert_eq!(
            loaded.last_check_at.map(|at| at.unix_timestamp()),
            Some(now.unix_timestamp())
        );
        assert_eq!(loaded.available_version.as_deref(), Some("0.1.8"));
        assert!(!check_is_due(&loaded, now + Duration::hours(1), false));
        assert!(check_is_due(&loaded, now + Duration::hours(25), false));
        assert!(check_is_due(&loaded, now + Duration::hours(1), true));
        let _ = std::fs::remove_dir_all(paths.root());
    }

    #[test]
    fn manual_check_preserves_last_check_at() {
        let earlier = OffsetDateTime::now_utc() - Duration::hours(3);
        let now = OffsetDateTime::now_utc();
        let mut disk = UpdateCheckState {
            last_check_at: Some(earlier),
            ..UpdateCheckState::default()
        };
        record_successful_check(
            &mut disk,
            now,
            false,
            Some(("0.1.12".into(), Some("notes".into()))),
        );
        assert_eq!(
            disk.last_check_at.map(|at| at.unix_timestamp()),
            Some(earlier.unix_timestamp())
        );
        assert_eq!(disk.available_version.as_deref(), Some("0.1.12"));
        assert_eq!(disk.available_notes.as_deref(), Some("notes"));
        assert!(!check_is_due(&disk, now, false));
    }

    #[test]
    fn background_check_advances_last_check_at() {
        let earlier = OffsetDateTime::now_utc() - Duration::hours(25);
        let now = OffsetDateTime::now_utc();
        let mut disk = UpdateCheckState {
            last_check_at: Some(earlier),
            available_version: Some("0.1.10".into()),
            ..UpdateCheckState::default()
        };
        record_successful_check(&mut disk, now, true, None);
        assert_eq!(
            disk.last_check_at.map(|at| at.unix_timestamp()),
            Some(now.unix_timestamp())
        );
        assert!(disk.available_version.is_none());
        assert!(!check_is_due(&disk, now + Duration::hours(1), false));
    }

    #[test]
    fn only_check_app_updates_changed_ignores_other_fields() {
        let off = AppSettings {
            check_app_updates: false,
            ..AppSettings::default()
        };
        let on = AppSettings {
            check_app_updates: true,
            ..AppSettings::default()
        };
        assert!(only_check_app_updates_changed(&off, &on));
        let mut other = on.clone();
        other.mixed_port = 18080;
        assert!(!only_check_app_updates_changed(&off, &other));
    }

    #[test]
    fn release_not_found_is_feed_unavailable() {
        assert_eq!(
            check_error_code(&tauri_plugin_updater::Error::ReleaseNotFound),
            ERR_UPDATE_FEED_UNAVAILABLE
        );
        assert_eq!(
            check_error_code(&tauri_plugin_updater::Error::EmptyEndpoints),
            ERR_UPDATE_CHECK_FAILED
        );
    }

    #[test]
    fn linux_in_app_update_uses_bundle_type_and_rejects_inherited_appimage() {
        use std::ffi::OsStr;
        use std::path::Path;
        use tauri::utils::config::BundleType;

        let mount_exe = Path::new("/tmp/.mount_icebox123/usr/bin/ice-box");
        let deb_exe = Path::new("/usr/bin/ice-box");

        // Packaged bundle type is authoritative when embedded by tauri-bundler.
        assert!(in_app_update_supported_with(
            Some(BundleType::AppImage),
            None,
            None,
            Some(mount_exe),
        ));
        assert!(!in_app_update_supported_with(
            Some(BundleType::Deb),
            Some(OsStr::new("/home/u/Cursor.AppImage")),
            Some(OsStr::new("/tmp/.mount_Cursor123")),
            Some(deb_exe),
        ));

        // Dev/unpatched fallback (bundle_type == None): genuine AppImage passes.
        assert!(in_app_update_supported_with(
            None,
            Some(OsStr::new("/home/u/ice-box.AppImage")),
            Some(OsStr::new("/tmp/.mount_icebox123")),
            Some(mount_exe),
        ));
        assert!(in_app_update_supported_with(
            None,
            Some(OsStr::new("/home/u/ice-box.AppImage")),
            None,
            Some(mount_exe),
        ));

        // Foreign $APPIMAGE inherited from another AppImage's terminal on a
        // `/usr/bin/ice-box` install must return false.
        assert!(!in_app_update_supported_with(
            None,
            Some(OsStr::new("/home/u/Cursor.AppImage")),
            Some(OsStr::new("/tmp/.mount_Cursor123")),
            Some(deb_exe),
        ));
        assert!(!in_app_update_supported_with(
            None,
            Some(OsStr::new("/home/u/Cursor.AppImage")),
            None,
            Some(deb_exe),
        ));
        assert!(!in_app_update_supported_with(
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("/tmp/.mount_icebox123")),
            Some(mount_exe),
        ));
        assert!(!in_app_update_supported_with(
            None,
            None,
            None,
            Some(deb_exe)
        ));
    }

    #[test]
    fn release_download_url_targets_tag_or_latest() {
        assert_eq!(
            release_download_url(Some("0.5.0")),
            "https://github.com/yilong-musk/ice-box/releases/tag/v0.5.0"
        );
        assert_eq!(
            release_download_url(Some("v0.5.0")),
            "https://github.com/yilong-musk/ice-box/releases/tag/v0.5.0"
        );
        assert_eq!(
            release_download_url(None),
            "https://github.com/yilong-musk/ice-box/releases/latest"
        );
    }

    #[test]
    fn restart_env_strips_autostart_flag_while_preserving_other_args() {
        use std::ffi::OsString;

        let mut env = tauri::Env::default();
        env.args_os = vec![
            OsString::from("/opt/ice-box.AppImage"),
            OsString::from(crate::autostart::AUTOSTART_FLAG),
            OsString::from("--other"),
        ];
        let cleaned = restart_env_without_autostart(env);
        assert_eq!(
            cleaned.args_os,
            vec![
                OsString::from("/opt/ice-box.AppImage"),
                OsString::from("--other"),
            ]
        );
    }
}
