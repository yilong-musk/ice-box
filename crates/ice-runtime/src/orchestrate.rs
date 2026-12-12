// SPDX-License-Identifier: GPL-3.0-or-later

//! Start / Stop / Apply orchestration. Does not touch system proxy from crates.

use ice_config::{
    build_direct_only_config_with_dot, build_runtime_config_with_dot, clash_mode_name,
    config_to_pretty_json, ensure_clash_api_secret, load_group_selections, load_rule_overrides,
    load_settings_for, restore_runtime_config_from_bak, save_settings_for,
    write_runtime_config_bytes, AppError, AppPaths, AppSettings, BuildInput, CaptureIntent,
    ErrorCode, HostPlatform, LocalTemplate, NormalizedProfile, SelectedDot, TunDnsPlan, UiMessage,
};
use ice_core::{
    get_mode, resolve_singbox_binary, resolve_singbox_binary_preferring_resource, set_mode,
    CoreHandle, CorePaths, CoreStatus, HealthEndpoints, ReloadOutcome,
};
use ice_engine::{
    host_platform, load_index, resolve_selected_tag, ProfileCache, SubscriptionError,
    SubscriptionPaths,
};
use ice_proxy_sys::{
    apply_and_record, disk_proxy_state, is_proxy_live_applied, restore_and_clear_flag,
    DiskProxyState, ProxyEndpoints, SystemProxy,
};
use std::path::{Path, PathBuf};

/// Drops cached rule and DNS bodies when a config build finishes.
struct ReleaseRuleBodies<'a>(&'a ProfileCache);

impl Drop for ReleaseRuleBodies<'_> {
    fn drop(&mut self) {
        self.0.release_rule_bodies();
    }
}

pub fn repo_third_party_singbox() -> PathBuf {
    // crates/ice-runtime → repo root
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/sing-box")
}

/// Remove leftover `geoip-*.srs` / `geosite-*.srs` files from the app data dir.
///
/// Call this once during process startup, before config generation or rule-set
/// refresh reads the directory. Subscriptions download the sets they
/// reference. A missing directory is left alone. Other files in the directory
/// stay.
pub fn purge_leftover_rule_sets(app_paths: &AppPaths) {
    let target = app_paths.geoip_dir();
    let Ok(entries) = std::fs::read_dir(&target) else {
        return;
    };
    let mut removed = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.ends_with(".srs") && (name.starts_with("geoip-") || name.starts_with("geosite-")))
        {
            continue;
        }
        if let Err(err) = std::fs::remove_file(entry.path()) {
            tracing::warn!(
                file = %entry.path().display(),
                error = %err,
                "leftover bundled rule-set was not removed"
            );
        } else {
            removed = true;
        }
    }
    if removed {
        ice_config::invalidate_geoip_code_cache();
    }
}

pub fn build_core_paths(
    app_paths: &AppPaths,
    settings: &AppSettings,
    binary: PathBuf,
) -> Result<CorePaths, AppError> {
    Ok(core_paths(
        app_paths,
        settings,
        binary,
        ensure_clash_api_secret(&app_paths.clash_api_secret())?,
    ))
}

/// Always builds paths so TUN fail-closed restore can restart the diagnostic
/// core even when the secret file cannot be read or created.
pub(crate) fn build_core_paths_best_effort(
    app_paths: &AppPaths,
    settings: &AppSettings,
    binary: PathBuf,
) -> CorePaths {
    let clash_api_secret =
        ensure_clash_api_secret(&app_paths.clash_api_secret()).unwrap_or_else(|err| {
            tracing::warn!(
                error = %err,
                "could not load clash api secret while restoring diagnostic core"
            );
            String::new()
        });
    core_paths(app_paths, settings, binary, clash_api_secret)
}

fn core_paths(
    app_paths: &AppPaths,
    settings: &AppSettings,
    binary: PathBuf,
    clash_api_secret: String,
) -> CorePaths {
    // With allow_lan the mixed inbound binds 0.0.0.0; probe/UI keep loopback so the
    // health check and displayed endpoint always work.
    let probe_host = if settings.allow_lan {
        "127.0.0.1"
    } else {
        &settings.mixed_listen
    };
    CorePaths {
        binary,
        extra_binaries: elevated_core_binaries(),
        config: app_paths.config(),
        log_file: app_paths.core_log(),
        pid_file: app_paths.pid(),
        inbound_host: probe_host.to_string(),
        inbound_port: settings.mixed_port,
        clash_api_host: settings.clash_api_listen.clone(),
        clash_api_port: settings.clash_api_port,
        clash_api_secret,
        allow_lan: settings.allow_lan,
    }
}

fn runtime_template(
    app_paths: &AppPaths,
    settings: &AppSettings,
) -> Result<LocalTemplate, AppError> {
    let mut template = LocalTemplate::from(settings);
    template.clash_api_secret = ensure_clash_api_secret(&app_paths.clash_api_secret())?;
    Ok(template)
}

/// Protected sing-box copies started by the macOS/Linux helper or Windows launcher.
pub(crate) fn elevated_core_binaries() -> Vec<std::path::PathBuf> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        vec![std::path::PathBuf::from(
            ice_tun_sys::install_paths::CORE_BIN_DEST,
        )]
    }
    #[cfg(windows)]
    {
        vec![ice_tun_sys::protected_bin_dir(&ice_tun_sys::program_files_dir()).join("sing-box.exe")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Vec::new()
}

/// Bundled sing-box plus protected copies that a leftover elevated session
/// may still be running. Used when reclaiming a pid file.
pub(crate) fn orphan_reclaim_cores() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(bin) = resolve_binary(None) {
        out.push(bin);
    }
    out.extend(elevated_core_binaries());
    out
}

pub fn endpoints_from_settings(settings: &AppSettings) -> ProxyEndpoints {
    let host = if settings.allow_lan {
        "127.0.0.1".to_string()
    } else {
        settings.mixed_listen.clone()
    };
    // macOS sets a real SOCKS service, so the live check must verify it.
    // Windows must not: WinInet `socks=` is parsed as SOCKS4 and preferred for
    // `wss://`, which resolves Discord's gateway on the client. The mixed port
    // still accepts SOCKS from apps that configure it directly.
    #[cfg(windows)]
    let (socks_host, socks_port) = (None, None);
    #[cfg(not(windows))]
    let (socks_host, socks_port) = (Some(host.clone()), Some(settings.mixed_port));
    ProxyEndpoints {
        http_host: host,
        http_port: settings.mixed_port,
        socks_host,
        socks_port,
    }
}

/// When `selected_tag` no longer exists in the active profile (e.g. subscription switch),
/// persist the resolved fallback so UI and on-disk settings stay aligned.
pub fn reconcile_selected_tag_in_settings(
    app_paths: &AppPaths,
    settings: &AppSettings,
    profile: &NormalizedProfile,
) -> Result<AppSettings, AppError> {
    let updated = reconcile_selected_tag(settings, profile);
    if updated.selected_tag != settings.selected_tag {
        save_settings_for(&app_paths.settings(), &updated, host_platform())?;
    }
    Ok(updated)
}

/// Move the app-owned Clash API port off a taken port (see
/// [`ice_core::relocate_clash_api_port`]) and persist the pick.
///
/// Call only while the app-managed core is stopped: a live core holds the port
/// itself and would read as "in use".
pub(crate) fn ensure_clash_api_port_available(
    app_paths: &AppPaths,
    settings: AppSettings,
) -> Result<AppSettings, AppError> {
    match ice_core::relocate_clash_api_port(&settings)? {
        Some(updated) => {
            save_settings_for(&app_paths.settings(), &updated, host_platform())?;
            Ok(updated)
        }
        None => Ok(settings),
    }
}

/// Resolve `selected_tag` against the active profile **without** writing disk.
///
/// The capture controller uses this to pre-reconcile a transition candidate so
/// `generate_config` never persists settings mid-transition (`docs/tun.md` commits
/// `settings.json` only after the requested backend is healthy).
pub fn reconcile_selected_tag(settings: &AppSettings, profile: &NormalizedProfile) -> AppSettings {
    let resolved = resolve_selected_tag(settings.selected_tag.as_deref(), profile);
    if settings.selected_tag.as_ref() != resolved.as_ref() {
        let mut updated = settings.clone();
        updated.selected_tag = resolved;
        updated
    } else {
        settings.clone()
    }
}

/// Write `config` only when it differs from the current `config.json`, so
/// no-op applies skip the full copy + fsync churn. Returns whether the file
/// was rewritten. The .bak only advances on real changes, which is exactly
/// when the reload-failure rollback path can need it.
fn write_config_if_changed<C: serde::Serialize>(
    config_path: &Path,
    bak_path: &Path,
    config: &C,
) -> Result<bool, AppError> {
    let rendered = config_to_pretty_json(config)?;
    let unchanged = std::fs::read_to_string(config_path)
        .map(|existing| existing == rendered)
        .unwrap_or(false);
    if unchanged {
        return Ok(false);
    }
    // Reuse the already-rendered text (no second serialization).
    write_runtime_config_bytes(config_path, bak_path, &rendered)?;
    Ok(true)
}

/// Persist a node / group-member selection into the existing runtime config by
/// patching the target selector's `default` — the live switch already happened
/// via the Clash API, so a full rebuild would only re-bake the same default for
/// restarts. `Ok(false)` when the target selector cannot be located (caller
/// falls back to a full [`generate_config`]); mirrors `build_runtime_config`'s
/// member check (a selector default must be one of its members).
pub fn patch_selected_tag_default(
    app_paths: &AppPaths,
    selector_tag: &str,
    tag: &str,
) -> Result<bool, AppError> {
    let config_path = app_paths.config();
    let raw = match std::fs::read_to_string(&config_path) {
        Ok(raw) => raw,
        Err(_) => return Ok(false),
    };
    let Ok(mut config) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(false);
    };
    let Some(outbounds) = config.get_mut("outbounds").and_then(|v| v.as_array_mut()) else {
        return Ok(false);
    };
    let Some(selector) = outbounds.iter_mut().find(|ob| {
        ob.get("tag").and_then(|v| v.as_str()) == Some(selector_tag)
            && ob.get("type").and_then(|v| v.as_str()) == Some("selector")
    }) else {
        return Ok(false);
    };
    let is_member = selector
        .get("outbounds")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).any(|m| m == tag))
        .unwrap_or(false);
    if !is_member {
        return Ok(false);
    }
    selector
        .as_object_mut()
        .ok_or_else(|| AppError::new(ErrorCode::ConfigInvalid, "config outbounds not objects"))?
        .insert("default".into(), serde_json::Value::String(tag.to_string()));
    let _ = write_config_if_changed(&config_path, &app_paths.config_bak(), &config)?;
    Ok(true)
}

/// Resolvers for this config build. `chosen` is the TUN transition's pair.
///
/// Only a Windows TUN capture consumes the selection; a system-proxy build keeps
/// the OS resolver, so probing public DoT there would only strand DNS on a
/// network that filters port 853. Other platforms do not use the selection.
fn dot_for_build(
    platform: HostPlatform,
    intent: CaptureIntent,
    chosen: Option<TunDnsPlan>,
) -> TunDnsPlan {
    if let Some(chosen) = chosen {
        return chosen;
    }
    let dot = if ice_config::tun_avoids_local_dns(platform, intent) {
        crate::dot_probe::dot_resolvers_for_config()
    } else {
        SelectedDot::fallback()
    };
    TunDnsPlan::Direct(dot)
}

fn direct_dot(plan: TunDnsPlan) -> SelectedDot {
    match plan {
        TunDnsPlan::Direct(dot) => dot,
        TunDnsPlan::ViaProxy { .. } => SelectedDot::fallback(),
    }
}

/// Rebuild `config.json` from the single active subscription profile. Returns
/// whether the config changed on disk (no-op applies are detected and skip the
/// write, the .bak rotation, and — in [`orchestrate_apply`] — the reload).
///
/// `capture_intent` is supplied explicitly by the caller (`docs/tun.md`): automatic core start
/// and diagnostic paths pass [`CaptureIntent::Diagnostic`]; the TUN controller
/// passes `Tun` only during a TUN capture transition.
///
/// Test and acceptance entry point for callers without a `ProfileCache`.
#[cfg(test)]
pub fn generate_config(
    app_paths: &AppPaths,
    settings: &AppSettings,
    capture_intent: CaptureIntent,
) -> Result<bool, AppError> {
    generate_config_with_cache(app_paths, settings, capture_intent, None)
}

/// Like [`generate_config`], using the host-owned [`ProfileCache`] (SUB-6).
pub fn generate_config_with_cache(
    app_paths: &AppPaths,
    settings: &AppSettings,
    capture_intent: CaptureIntent,
    cache: Option<&ProfileCache>,
) -> Result<bool, AppError> {
    generate_config_with_dot(app_paths, settings, capture_intent, cache, None)
}

/// [`generate_config_with_cache`] with a DNS-over-TLS pair already chosen.
///
/// `dot` is `Some` only when the TUN transition probed before routes were
/// installed. Passing it keeps that fail-closed result in the Windows config.
pub(crate) fn generate_config_with_dot(
    app_paths: &AppPaths,
    settings: &AppSettings,
    capture_intent: CaptureIntent,
    cache: Option<&ProfileCache>,
    dot: Option<TunDnsPlan>,
) -> Result<bool, AppError> {
    let scratch;
    let cache = match cache {
        Some(cache) => cache,
        None => {
            scratch = ProfileCache::new();
            &scratch
        }
    };
    // Declared before `profile` so it runs after that `Arc` is dropped and can
    // clear rule and DNS bodies in place.
    let _release_rules = ReleaseRuleBodies(cache);
    let sub_paths = SubscriptionPaths::from_app(app_paths);
    let index = load_index(&sub_paths).map_err(AppError::from)?;
    let platform = host_platform();
    let profile = match cache.load_active(&sub_paths, &index, platform) {
        Ok(profile) => profile,
        Err(SubscriptionError::NoActiveSubscription) => {
            // First-run / all subscriptions removed: fall back to a direct-only
            // config so Start keeps working (system proxy + inbound, all traffic
            // direct) until a subscription is imported.
            let template = runtime_template(app_paths, settings)?;
            let config = build_direct_only_config_with_dot(
                &template,
                capture_intent,
                platform,
                direct_dot(dot_for_build(platform, capture_intent, dot.clone())),
            )?;
            return write_config_if_changed(&app_paths.config(), &app_paths.config_bak(), &config);
        }
        Err(err) => return Err(AppError::from(err)),
    };
    if profile.nodes.is_empty() {
        // Active subscription exists but yields no leaf outbounds (e.g. groups-only, or a
        // hand-edited profile): nothing usable to route through — direct-only fallback so
        // Start/Apply keep working (build_runtime_config errors on empty nodes).
        let template = runtime_template(app_paths, settings)?;
        let config = build_direct_only_config_with_dot(
            &template,
            capture_intent,
            platform,
            direct_dot(dot_for_build(platform, capture_intent, dot)),
        )?;
        return write_config_if_changed(&app_paths.config(), &app_paths.config_bak(), &config);
    }
    let settings = reconcile_selected_tag_in_settings(app_paths, settings, &profile)?;
    let selected = resolve_selected_tag(settings.selected_tag.as_deref(), &profile);
    let group_selections = load_group_selections(&app_paths.group_selections());
    let rule_overrides = load_rule_overrides(&app_paths.rule_overrides());
    let template = runtime_template(app_paths, &settings)?;
    let config = build_runtime_config_with_dot(
        &BuildInput {
            template,
            profile,
            selected_tag: selected,
            geoip_rule_set_dir: Some(app_paths.geoip_dir()),
            rule_set_cache_dir: Some(app_paths.rule_set_cache_dir()),
            group_selections,
            rule_overrides,
            capture_intent,
            tun_exclude_package: None,
            shared_root: None,
            platform,
        },
        dot_for_build(platform, capture_intent, dot),
    )?;
    write_config_if_changed(&app_paths.config(), &app_paths.config_bak(), &config)
}

pub fn resolve_binary(resource_dir: Option<&Path>) -> Result<PathBuf, AppError> {
    resolve_binary_with_preference(resource_dir, false)
}

pub fn resolve_binary_with_preference(
    resource_dir: Option<&Path>,
    prefer_resource: bool,
) -> Result<PathBuf, AppError> {
    let dev = repo_third_party_singbox();
    if prefer_resource {
        resolve_singbox_binary_preferring_resource(&dev, resource_dir).map_err(AppError::from)
    } else {
        resolve_singbox_binary(&dev, resource_dir).map_err(AppError::from)
    }
}

/// Start: generate config → core.start.
///
/// System proxy is **not** applied here — the home-page "Start proxy service" button
/// calls [`orchestrate_enable_system_proxy`]. Quitting the app still restores
/// any applied system proxy via [`orchestrate_stop`].
///
/// Automatic core start always uses [`CaptureIntent::Diagnostic`]: the TUN
/// inbound exists in `config.json` only while a TUN capture transition is in
/// flight or active (`docs/tun.md`, product model).
#[cfg(test)]
pub fn orchestrate_start(
    app_paths: &AppPaths,
    settings: &AppSettings,
    core: &mut dyn CoreHandle,
    binary: PathBuf,
    capture_intent: CaptureIntent,
) -> Result<Option<String>, AppError> {
    orchestrate_start_with_cache(app_paths, settings, core, binary, capture_intent, None)
}

/// Like [`orchestrate_start`], sharing the host [`ProfileCache`] (SUB-6).
pub fn orchestrate_start_with_cache(
    app_paths: &AppPaths,
    settings: &AppSettings,
    core: &mut dyn CoreHandle,
    binary: PathBuf,
    capture_intent: CaptureIntent,
    cache: Option<&ProfileCache>,
) -> Result<Option<String>, AppError> {
    generate_config_with_cache(app_paths, settings, capture_intent, cache)?;

    let core_paths = build_core_paths(app_paths, settings, binary)?;
    core.start(&core_paths).map_err(AppError::from)?;
    Ok(None)
}

/// Take over the OS system proxy while the core is already Running.
///
/// If a previous apply is still recorded on disk (including after the OS proxy was
/// changed externally), restore first so [`apply_and_record`] can snapshot cleanly.
pub fn orchestrate_enable_system_proxy(
    app_paths: &AppPaths,
    settings: &AppSettings,
    core: &dyn CoreHandle,
    proxy: &dyn SystemProxy,
) -> Result<(), AppError> {
    if core.state().status != CoreStatus::Running {
        return Err(AppError::new(
            ErrorCode::CoreInvalidState,
            "core is not running; cannot start the system proxy",
        ));
    }
    if !proxy.is_available() {
        return Err(AppError::new(
            ErrorCode::ProxyApplyFailed,
            "system proxy is not supported on this platform",
        ));
    }
    let endpoints = endpoints_from_settings(settings);
    if is_proxy_live_applied(proxy, &app_paths.proxy_backup(), &endpoints) {
        return Ok(());
    }
    let backup_path = app_paths.proxy_backup();
    match ice_proxy_sys::ProxyBackupFile::load(&backup_path) {
        Ok(record) => {
            if record.applied || record.pending_apply {
                restore_and_clear_flag(&backup_path, proxy).map_err(AppError::from)?;
            }
        }
        Err(_) if backup_path.exists() => {
            ice_proxy_sys::recover_if_applied_hinted(&backup_path, proxy, Some(&endpoints))
                .map_err(AppError::from)?;
        }
        Err(_) => {}
    }
    apply_and_record(&backup_path, proxy, &endpoints).map_err(AppError::from)
}

/// Restore the OS system proxy without stopping the core.
pub fn orchestrate_disable_system_proxy(
    app_paths: &AppPaths,
    proxy: &dyn SystemProxy,
) -> Result<(), AppError> {
    restore_and_clear_flag(&app_paths.proxy_backup(), proxy).map_err(AppError::from)?;
    Ok(())
}

/// Stop: kill the core first, then restore the system proxy.
///
/// The core is stopped before the proxy is restored so a stop failure leaves
/// the applied proxy untouched: the app keeps running with a live core, and
/// the UI keeps reporting what the OS is actually using. Restoring first would
/// turn the proxy off while the core is still alive, so a failed stop would
/// strand the app showing "proxy on" with no working OS proxy.
pub fn orchestrate_stop(
    app_paths: &AppPaths,
    core: &mut dyn CoreHandle,
    proxy: &dyn SystemProxy,
) -> Result<(), AppError> {
    core.stop(&app_paths.pid()).map_err(AppError::from)?;
    if let Err(err) = restore_and_clear_flag(&app_paths.proxy_backup(), proxy) {
        tracing::error!(error = %err, "restore system proxy during stop");
        return Err(AppError::new(
            ErrorCode::ProxyRestoreFailed,
            format!("core stopped, but system proxy recovery failed: {err}"),
        ));
    }
    Ok(())
}

/// Restore system proxy after sing-box exits unexpectedly while the app keeps running.
/// Returns a UI warning when restore was needed but failed.
pub fn restore_proxy_after_unexpected_core_exit(
    app_paths: &AppPaths,
    proxy: &dyn SystemProxy,
) -> Option<UiMessage> {
    match restore_and_clear_flag(&app_paths.proxy_backup(), proxy) {
        Ok(true) => {
            tracing::info!("restored system proxy after unexpected sing-box exit");
            None
        }
        Ok(false) => None,
        Err(err) => {
            tracing::error!(error = %err, "proxy restore after unexpected core exit");
            Some(UiMessage::new("recover.proxyAfterExit").with("detail", err.to_string()))
        }
    }
}

/// One runtime transition: the settings before and after, the live core and
/// proxy handles, and the binary a start or reload would run.
pub struct RuntimeOp<'a> {
    pub app_paths: &'a AppPaths,
    pub settings: &'a AppSettings,
    pub previous_settings: &'a AppSettings,
    pub core: &'a mut dyn CoreHandle,
    pub proxy: &'a dyn SystemProxy,
    pub binary: PathBuf,
    pub capture_intent: CaptureIntent,
}

/// Apply subscriptions/settings to disk; if Running, reload (and sync system
/// proxy when needed). Test-only: production callers supply a `ProfileCache`.
#[cfg(test)]
pub fn orchestrate_apply(op: RuntimeOp<'_>) -> Result<(), AppError> {
    orchestrate_apply_with_cache(op, None)
}

/// Like [`orchestrate_apply`], sharing the host [`ProfileCache`] (SUB-6).
pub fn orchestrate_apply_with_cache(
    op: RuntimeOp<'_>,
    cache: Option<&ProfileCache>,
) -> Result<(), AppError> {
    let RuntimeOp {
        app_paths,
        settings,
        previous_settings,
        core,
        proxy,
        binary,
        capture_intent,
    } = op;
    // generate_config falls back to a direct-only config when no subscription /
    // no usable nodes exist, so Apply always writes a valid config.json.
    let config_changed = generate_config_with_cache(app_paths, settings, capture_intent, cache)?;

    let status = core.state().status;
    if status != CoreStatus::Running {
        return Ok(());
    }

    // No-op apply: the runtime config is byte-identical, so nothing the core
    // runs could have changed (endpoints, mode, rules are all baked into it).
    // Skip the reload and the proxy re-sync entirely.
    if !config_changed {
        tracing::debug!("apply: config unchanged, skipping reload");
        return Ok(());
    }

    let core_paths = build_core_paths(app_paths, settings, binary)?;
    let previous_endpoints = endpoints_from_settings(previous_settings);
    let new_endpoints = endpoints_from_settings(settings);
    let inbound_changed = previous_endpoints.http_port != new_endpoints.http_port
        || previous_endpoints.http_host != new_endpoints.http_host
        || previous_endpoints.socks_port != new_endpoints.socks_port
        || previous_endpoints.socks_host != new_endpoints.socks_host;

    match core.reload(&core_paths) {
        Ok(ReloadOutcome::HotReloaded | ReloadOutcome::Restarted) => {
            sync_system_proxy_after_reload(
                app_paths,
                proxy,
                previous_settings,
                settings,
                &new_endpoints,
                inbound_changed,
            )
        }
        Err(err) => {
            if core.needs_proxy_restore() {
                let _ = restore_and_clear_flag(&app_paths.proxy_backup(), proxy);
                core.clear_needs_proxy_restore();
            }
            rollback_runtime_config_after_reload_failure(
                app_paths,
                previous_settings,
                capture_intent,
                cache,
            );
            Err(AppError::from(err))
        }
    }
}

/// Reconcile system proxy after a successful hot reload / restart.
/// Only touches the OS proxy when the user already enabled it (on-disk applied).
fn sync_system_proxy_after_reload(
    app_paths: &AppPaths,
    proxy: &dyn SystemProxy,
    _previous_settings: &AppSettings,
    _settings: &AppSettings,
    new_endpoints: &ProxyEndpoints,
    inbound_changed: bool,
) -> Result<(), AppError> {
    match disk_proxy_state(&app_paths.proxy_backup()) {
        DiskProxyState::NotApplied => return Ok(()),
        DiskProxyState::Applied | DiskProxyState::PendingApply => {}
        DiskProxyState::Unknown => {
            if !is_proxy_live_applied(proxy, &app_paths.proxy_backup(), new_endpoints) {
                return Ok(());
            }
        }
    }
    if !inbound_changed {
        return Ok(());
    }
    if let Err(err) = restore_and_clear_flag(&app_paths.proxy_backup(), proxy) {
        return Err(AppError::new(
            ErrorCode::ProxyRestoreFailed,
            format!(
            "core reloaded, but the previous system proxy settings could not be restored before syncing; aborted to avoid overwriting the backup ({err})"
        ),
        ));
    }
    // Single attempt: a retry would mutate the OS proxy a second time while the
    // first attempt may already have partially applied, and the reported error
    // must come from the attempt that actually failed.
    apply_and_record(&app_paths.proxy_backup(), proxy, new_endpoints).map_err(|err| {
        AppError::new(
            ErrorCode::ProxyApplyFailedCoreReloaded,
            format!(
                "core is running on the new port {}:{}, but the system proxy could not be synced; check permissions or set the system proxy manually ({})",
                new_endpoints.http_host, new_endpoints.http_port, err
            ),
        )
    })
}

pub fn current_settings(app_paths: &AppPaths) -> Result<AppSettings, AppError> {
    load_settings_for(&app_paths.settings(), host_platform())
}

/// True when the on-disk `config.json` (the config the running core was started from)
/// carries the `clash_mode` route rules. Under the pinned core the runtime
/// `mode-list` is always `[<default_mode>]`, so a `PATCH /configs` to a different mode is
/// silently ignored and mode switching must rebuild + reload (SIGHUP on Unix) so the new
/// `default_mode` is baked in; the `clash_mode` rules make the baked mode take effect at
/// match time. Old-style configs (pre-Slice 4c) strip rules in global/direct mode and have
/// no `clash_mode` rule. This check gates whether the running config already routes by
/// `clash_mode` before attempting the forward-compatible PATCH fast path.
pub fn running_config_supports_clash_mode(app_paths: &AppPaths) -> bool {
    let Ok(raw) = std::fs::read_to_string(app_paths.config()) else {
        return false;
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    config["route"]["rules"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|r| r.get("clash_mode").is_some()))
}

/// Switch routing mode.
///
/// Under the pinned core the runtime Clash `mode-list` is `[<default_mode>]`, so
/// a `PATCH /configs` to another mode is ignored and the verification below
/// falls through to the rebuild + reload/restart path. The PATCH stays as a
/// forward-compatible capability gate. While stopped the switch only persists
/// settings; `config.json` intentionally lags while running.
///
/// The shell uses the TUN-aware [`orchestrate_set_proxy_mode_with_apply`]
/// variant, which routes the fallback through the capture controller.
#[cfg(test)]
pub fn orchestrate_set_proxy_mode(
    op: RuntimeOp<'_>,
    live_mode_ok: &mut bool,
) -> Result<(), AppError> {
    orchestrate_set_proxy_mode_with_apply(op, live_mode_ok, orchestrate_apply)
}

/// [`orchestrate_set_proxy_mode`] with an injectable rebuild + reload step;
/// the shell passes a TUN-aware apply while TUN capture is active.
///
/// `live_mode_ok` is the caller's probe result cache (starts `true`): the
/// `PATCH /configs` attempt is made once per process and, when the runtime does
/// not honor it, the caller's cache is flipped to `false` so later switches
/// skip the two wasted HTTP roundtrips. Forward-compatible — a core that does
/// honor live mode switches keeps the fast path forever.
pub fn orchestrate_set_proxy_mode_with_apply(
    op: RuntimeOp<'_>,
    live_mode_ok: &mut bool,
    apply: impl FnOnce(RuntimeOp<'_>) -> Result<(), AppError>,
) -> Result<(), AppError> {
    if op.core.state().status != CoreStatus::Running {
        return Ok(());
    }
    if *live_mode_ok && running_config_supports_clash_mode(op.app_paths) {
        let endpoints = HealthEndpoints::new(
            op.settings.clash_api_listen.clone(),
            op.settings.clash_api_port,
        )
        .with_secret(ensure_clash_api_secret(&op.app_paths.clash_api_secret())?);
        let mode_name = clash_mode_name(op.settings.proxy_mode);
        match set_mode(&endpoints, mode_name) {
            Ok(()) if get_mode(&endpoints).ok().as_deref() == Some(mode_name) => {
                tracing::info!(mode = %mode_name, "routing mode switched live via Clash API");
                return Ok(());
            }
            Ok(()) => {
                tracing::warn!(
                    mode = %mode_name,
                    "clash PATCH /configs accepted but runtime mode did not change; disabling live mode switch and falling back to rebuild + reload"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "clash PATCH /configs failed; disabling live mode switch and falling back to rebuild + reload"
                );
            }
        }
        *live_mode_ok = false;
    }
    apply(op)
}

/// Prefer restoring the last good on-disk config; fall back to regenerating from settings.
fn rollback_runtime_config_after_reload_failure(
    app_paths: &AppPaths,
    previous_settings: &AppSettings,
    capture_intent: CaptureIntent,
    cache: Option<&ProfileCache>,
) {
    match restore_runtime_config_from_bak(&app_paths.config(), &app_paths.config_bak()) {
        Ok(true) => {
            tracing::info!("restored config.json from config.json.bak after reload failure");
        }
        Ok(false) => {
            if let Err(rollback) =
                generate_config_with_cache(app_paths, previous_settings, capture_intent, cache)
            {
                tracing::error!(
                    error = %rollback,
                    "failed to regenerate config after reload failure (no .bak present)"
                );
            }
        }
        Err(restore_err) => {
            tracing::error!(
                error = %restore_err,
                "failed to restore config.json.bak after reload failure"
            );
            if let Err(rollback) =
                generate_config_with_cache(app_paths, previous_settings, capture_intent, cache)
            {
                tracing::error!(
                    error = %rollback,
                    "failed to regenerate config after .bak restore error"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{free_loopback_port, test_settings};
    use ice_config::NormalizedOutbound as NO;
    use ice_config::ProxyMode;
    use ice_core::{
        CoreController, ImmediateHealthProbe, ManagedProcess, MockClashApi, MockReloadMode,
        MockReloader, MockSpawner, ProcessSpawner, SequenceHealthProbe,
    };
    use ice_engine::{
        write_subscription_success, SubscriptionFormat, SubscriptionMeta, SubscriptionPaths,
    };
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    use ice_proxy_sys::create_system_proxy;
    use ice_proxy_sys::{NoopSystemProxy, ProxyBackup, ProxyBackupFile, ProxySysError};
    use std::cell::Cell;
    use std::fs;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use uuid::Uuid;

    #[test]
    fn purge_leftover_rule_sets_removes_shipped_names_only() {
        let root = std::env::temp_dir().join(format!(
            "ice-purge-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = AppPaths::new(&root);
        purge_leftover_rule_sets(&paths);

        let dir = paths.geoip_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("geoip-us.srs"), b"old").unwrap();
        fs::write(dir.join("geosite-us.srs"), b"old").unwrap();
        fs::write(dir.join("notes.txt"), b"keep").unwrap();
        purge_leftover_rule_sets(&paths);
        assert!(!dir.join("geoip-us.srs").exists());
        assert!(!dir.join("geosite-us.srs").exists());
        assert_eq!(fs::read(dir.join("notes.txt")).unwrap(), b"keep");
        let _ = fs::remove_dir_all(&root);
    }

    #[derive(Default)]
    struct TrackProxy {
        apply_calls: Cell<usize>,
        restore_calls: Cell<usize>,
        fail_apply: Cell<bool>,
        fail_restore: Cell<bool>,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl SystemProxy for TrackProxy {
        fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
            Ok(ProxyBackup::default())
        }

        fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
            self.order.lock().unwrap().push("apply");
            self.apply_calls.set(self.apply_calls.get() + 1);
            if self.fail_apply.get() {
                return Err(ProxySysError::ApplyFailed("mock apply fail".into()));
            }
            Ok(())
        }

        fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
            self.order.lock().unwrap().push("restore");
            self.restore_calls.set(self.restore_calls.get() + 1);
            if self.fail_restore.get() {
                return Err(ProxySysError::RestoreFailed("mock restore fail".into()));
            }
            Ok(())
        }
    }

    fn temp_app(label: &str) -> AppPaths {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-orch-{label}-{}",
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
    fn clash_api_port_kept_when_free() {
        let paths = temp_app("clash-port-free");
        let settings = test_settings();
        let resolved = ensure_clash_api_port_available(&paths, settings.clone()).unwrap();
        assert_eq!(resolved.clash_api_port, settings.clash_api_port);
        // Nothing to move, so nothing is written.
        assert!(!paths.settings().exists());
    }

    #[test]
    fn clash_api_port_moves_off_a_taken_port_and_persists() {
        let paths = temp_app("clash-port-taken");
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = holder.local_addr().unwrap().port();
        let settings = AppSettings {
            clash_api_port: taken,
            ..test_settings()
        };
        let resolved = ensure_clash_api_port_available(&paths, settings.clone()).unwrap();
        assert_ne!(resolved.clash_api_port, taken);
        assert_ne!(resolved.clash_api_port, settings.mixed_port);
        assert!(resolved.clash_api_port >= 1024);
        resolved.validate().unwrap();
        // Later readers (traffic stream, health probe) load the moved port.
        assert_eq!(
            current_settings(&paths).unwrap().clash_api_port,
            resolved.clash_api_port
        );
        drop(holder);
    }

    #[test]
    fn clash_api_port_moves_off_the_mixed_port() {
        let paths = temp_app("clash-port-mixed");
        let base = test_settings();
        let settings = AppSettings {
            clash_api_port: base.mixed_port,
            ..base
        };
        let resolved = ensure_clash_api_port_available(&paths, settings.clone()).unwrap();
        assert_ne!(resolved.clash_api_port, settings.mixed_port);
        resolved.validate().unwrap();
    }

    fn marker_bin(paths: &AppPaths) -> PathBuf {
        let bin = paths.root().join("sing-box");
        fs::write(&bin, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = fs::metadata(&bin).unwrap().permissions();
            p.set_mode(0o755);
            fs::set_permissions(&bin, p).unwrap();
        }
        bin
    }

    fn seed_one_node(paths: &AppPaths) {
        let sub = SubscriptionPaths::from_app(paths);
        let id = Uuid::new_v4();
        let meta = SubscriptionMeta {
            id,
            name: "t".into(),
            url: "https://example.com/s".into(),
            active: true,
            format: SubscriptionFormat::SingBox,
            node_count: 1,
            group_count: 0,
            rule_count: 0,
            has_dns: false,
            parse_warnings: vec![],
            last_updated: None,
            last_error: None,
            etag: None,
            last_modified: None,
            fetched_as: None,
            userinfo: None,
            provider_info: vec![],
            auto_update: false,
            auto_update_interval: None,
            source: ice_engine::SubscriptionSource::Remote,
        };
        let nodes = vec![NO {
            tag: "n1".into(),
            outbound: std::sync::Arc::new(serde_json::json!({
                "type": "socks",
                "tag": "n1",
                "server": "127.0.0.1",
                "server_port": 1080
            })),
        }];
        write_subscription_success(
            &sub,
            &meta,
            "{}",
            &ice_config::NormalizedProfile::from_nodes_only(nodes),
        )
        .unwrap();
    }

    fn mock_core_ok() -> CoreController<MockSpawner, ImmediateHealthProbe> {
        CoreController::with_deps(
            MockSpawner::with_start_pid(5000),
            ImmediateHealthProbe,
            Box::new(MockReloader::new(MockReloadMode::Ok)),
            Duration::from_millis(50),
            Duration::from_millis(50),
        )
    }

    /// A child that never acknowledges terminate or kill, mirroring the
    /// "process survived TERM and KILL" stop failure seen on Windows.
    struct StubbornProcess {
        id: u32,
    }

    impl ManagedProcess for StubbornProcess {
        fn id(&self) -> u32 {
            self.id
        }

        fn request_terminate(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn force_kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }

        fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
            Ok(None)
        }
    }

    struct StubbornSpawner;

    impl ProcessSpawner for StubbornSpawner {
        fn spawn(
            &self,
            _binary: &Path,
            _config: &Path,
            _log_file: &Path,
        ) -> Result<Box<dyn ManagedProcess>, ice_core::CoreError> {
            Ok(Box::new(StubbornProcess { id: 5000 }))
        }
    }

    fn mock_core_never_stops() -> CoreController<StubbornSpawner, ImmediateHealthProbe> {
        CoreController::with_deps(
            StubbornSpawner,
            ImmediateHealthProbe,
            Box::new(MockReloader::default()),
            Duration::from_millis(50),
            Duration::from_millis(10),
        )
    }

    /// `base` with `mixed_port` moved to a different free port (port-change
    /// scenarios; the new port must differ so rollback assertions hold).
    fn settings_with_other_mixed_port(base: &AppSettings) -> AppSettings {
        let mut changed = base.clone();
        while changed.mixed_port == base.mixed_port {
            changed.mixed_port = free_loopback_port();
        }
        changed
    }

    fn mock_core_with_reloader(
        reloader: MockReloader,
    ) -> CoreController<MockSpawner, ImmediateHealthProbe> {
        CoreController::with_deps(
            MockSpawner::with_start_pid(5000),
            ImmediateHealthProbe,
            Box::new(reloader),
            Duration::from_millis(50),
            Duration::from_millis(50),
        )
    }

    fn mock_core_fail_health() -> CoreController<MockSpawner, ice_core::FailingHealthProbe> {
        CoreController::with_deps(
            MockSpawner::with_start_pid(6000),
            ice_core::FailingHealthProbe,
            Box::new(MockReloader::default()),
            Duration::from_millis(20),
            Duration::from_millis(20),
        )
    }

    fn mock_core_reload_restart_fail() -> CoreController<MockSpawner, SequenceHealthProbe> {
        CoreController::with_deps(
            MockSpawner::with_start_pid(8000),
            SequenceHealthProbe::new(vec![
                Ok(()),
                Err(ice_core::CoreError::HealthcheckFailed(
                    "restart probe fail".into(),
                )),
            ]),
            Box::new(MockReloader::new(MockReloadMode::Http5xx)),
            Duration::from_millis(50),
            Duration::from_millis(50),
        )
    }

    #[test]
    fn start_without_subscription_runs_direct_only() {
        let paths = temp_app("empty");
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);

        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic)
            .expect("direct-only");
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(
            proxy.apply_calls.get(),
            0,
            "start must not take over system proxy; home button does"
        );
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        let tags: Vec<&str> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["tag"].as_str())
            .collect();
        assert_eq!(
            tags,
            ["direct", "block"],
            "no-subscription config is direct-only"
        );
        assert_eq!(config["route"]["final"], "direct");
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn enable_system_proxy_after_start() {
        let paths = temp_app("start-ok");
        seed_one_node(&paths);
        let settings = test_settings();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut core = mock_core_ok();
        let proxy = TrackProxy {
            order: order.clone(),
            ..TrackProxy::default()
        };
        let bin = marker_bin(&paths);

        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(proxy.apply_calls.get(), 0);
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        assert_eq!(proxy.apply_calls.get(), 1);
        let backup = ProxyBackupFile::load(&paths.proxy_backup()).unwrap();
        assert!(backup.applied);
        assert_eq!(order.lock().unwrap().as_slice(), &["apply"]);
        assert!(paths.config().is_file());
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn healthcheck_fail_no_applied() {
        let paths = temp_app("hc-fail");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_fail_health();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);

        let err = orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic)
            .expect_err("hc");
        assert_eq!(err.code, "core.healthcheck_failed");
        assert_eq!(proxy.apply_calls.get(), 0);
        if paths.proxy_backup().exists() {
            let b = ProxyBackupFile::load(&paths.proxy_backup()).unwrap();
            assert!(!b.applied);
        }
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn enable_system_proxy_fail_keeps_core() {
        let paths = temp_app("apply-fail");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy {
            fail_apply: Cell::new(true),
            ..TrackProxy::default()
        };
        let bin = marker_bin(&paths);

        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        let err = orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy)
            .expect_err("apply fail");
        assert_eq!(err.code, "proxy.apply_failed");
        assert_eq!(core.state().status, CoreStatus::Running);
        if paths.proxy_backup().exists() {
            let b = ProxyBackupFile::load(&paths.proxy_backup()).unwrap();
            assert!(!b.applied);
            assert!(!b.pending_apply);
        }
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn enable_system_proxy_with_noop_rejected_as_unavailable() {
        let paths = temp_app("noop-auto");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = NoopSystemProxy;
        let bin = marker_bin(&paths);

        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        let err = orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy)
            .expect_err("noop unavailable");
        assert_eq!(err.code, "proxy.apply_failed");
        assert!(err.message.contains("not supported"));
        assert!(!paths.proxy_backup().exists());
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn default_start_never_applies_system_proxy() {
        let paths = temp_app("platform-default");
        let settings = test_settings();
        assert!(
            !settings.auto_set_system_proxy,
            "legacy auto_set flag defaults off; home button controls system proxy"
        );
        let mut core = mock_core_ok();
        let bin = marker_bin(&paths);

        let warning =
            orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic)
                .expect("start core only");
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(warning, None);
        assert!(!ice_proxy_sys::is_proxy_applied_on_disk(
            &paths.proxy_backup()
        ));
        let _ = fs::remove_dir_all(paths.root());
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn real_backend_can_backup_without_mutating() {
        create_system_proxy()
            .backup()
            .expect("read-only backup must work in CI without mutating the OS proxy");
    }

    #[test]
    fn stop_kills_then_restores_idempotent() {
        let paths = temp_app("stop");
        seed_one_node(&paths);
        let settings = test_settings();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut core = mock_core_ok();
        let proxy = TrackProxy {
            order: order.clone(),
            ..TrackProxy::default()
        };
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();

        order.lock().unwrap().clear();
        orchestrate_stop(&paths, &mut core, &proxy).unwrap();
        assert_eq!(core.state().status, CoreStatus::Stopped);
        assert_eq!(order.lock().unwrap().as_slice(), &["restore"]);

        orchestrate_stop(&paths, &mut core, &proxy).unwrap();
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn stop_failure_keeps_system_proxy_applied() {
        let paths = temp_app("stop-fail-keeps-proxy");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_never_stops();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();

        let err = orchestrate_stop(&paths, &mut core, &proxy).expect_err("stop must fail");
        assert_eq!(err.code, "core.spawn_failed");
        assert_eq!(
            proxy.restore_calls.get(),
            0,
            "a failed stop must leave the applied system proxy untouched"
        );
        assert!(
            ProxyBackupFile::load(&paths.proxy_backup())
                .unwrap()
                .applied
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn stop_restore_failure_still_stops_core() {
        let paths = temp_app("stop-restore-fail");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let start_proxy = TrackProxy::default();
        let stop_proxy = TrackProxy {
            fail_restore: Cell::new(true),
            ..TrackProxy::default()
        };
        let bin = marker_bin(&paths);
        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &start_proxy).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);

        let err = orchestrate_stop(&paths, &mut core, &stop_proxy).expect_err("restore fail");
        assert_eq!(err.code, "proxy.restore_failed");
        assert_eq!(core.state().status, CoreStatus::Stopped);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn apply_while_stopped_only_writes_config() {
        let paths = temp_app("apply-stopped");
        seed_one_node(&paths);
        let settings = AppSettings::default();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);

        orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .unwrap();
        assert!(paths.config().is_file());
        assert_eq!(core.state().status, CoreStatus::Stopped);
        assert_eq!(proxy.apply_calls.get(), 0);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn apply_running_same_inbound_reloads_no_proxy() {
        let paths = temp_app("apply-reload");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        let apply_before = proxy.apply_calls.get();
        let restore_before = proxy.restore_calls.get();

        orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(proxy.apply_calls.get(), apply_before);
        assert_eq!(proxy.restore_calls.get(), restore_before);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn apply_running_port_change_restore_apply() {
        let paths = temp_app("apply-port");
        seed_one_node(&paths);
        let settings = test_settings();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut core = mock_core_ok();
        let proxy = TrackProxy {
            order: order.clone(),
            ..TrackProxy::default()
        };
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();

        let new_settings = AppSettings {
            mixed_port: 17900,
            ..settings.clone()
        };
        order.lock().unwrap().clear();
        orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &new_settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .unwrap();
        assert!(order.lock().unwrap().contains(&"restore"));
        assert!(order.lock().unwrap().contains(&"apply"));
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn disable_system_proxy_keeps_core_running() {
        let paths = temp_app("disable-proxy");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        assert!(
            ProxyBackupFile::load(&paths.proxy_backup())
                .unwrap()
                .applied
        );

        orchestrate_disable_system_proxy(&paths, &proxy).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(proxy.restore_calls.get(), 1);
        assert!(
            !ProxyBackupFile::load(&paths.proxy_backup())
                .unwrap()
                .applied
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn enable_system_proxy_while_running() {
        let paths = temp_app("enable-proxy");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        assert_eq!(proxy.apply_calls.get(), 0);

        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        assert_eq!(proxy.apply_calls.get(), 1);
        assert!(
            ProxyBackupFile::load(&paths.proxy_backup())
                .unwrap()
                .applied
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn enable_restores_then_reapplies_when_disk_still_marked() {
        let paths = temp_app("enable-reapply");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(&paths, &settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        assert_eq!(proxy.apply_calls.get(), 1);

        // Disk still applied but live check fails (TrackProxy backup never matches) —
        // re-enable must restore first, then apply again.
        orchestrate_enable_system_proxy(&paths, &settings, &core, &proxy).unwrap();
        assert_eq!(proxy.restore_calls.get(), 1);
        assert_eq!(proxy.apply_calls.get(), 2);
        assert!(
            ProxyBackupFile::load(&paths.proxy_backup())
                .unwrap()
                .applied
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn subscription_mutations_trigger_apply_path() {
        // Exercise generate_config after seed — add/update/set_active/remove call Apply in commands;
        // here we assert generate_config succeeds after each store mutation.
        let paths = temp_app("sub-apply");
        let sub = SubscriptionPaths::from_app(&paths);
        let id = Uuid::new_v4();
        let meta = SubscriptionMeta {
            id,
            name: "t".into(),
            url: "https://example.com/s".into(),
            active: true,
            format: SubscriptionFormat::SingBox,
            node_count: 1,
            group_count: 0,
            rule_count: 0,
            has_dns: false,
            parse_warnings: vec![],
            last_updated: None,
            last_error: None,
            etag: None,
            last_modified: None,
            fetched_as: None,
            userinfo: None,
            provider_info: vec![],
            auto_update: false,
            auto_update_interval: None,
            source: ice_engine::SubscriptionSource::Remote,
        };
        let nodes = vec![NO {
            tag: "n1".into(),
            outbound: std::sync::Arc::new(
                serde_json::json!({"type":"socks","tag":"n1","server":"1.1.1.1","server_port":1}),
            ),
        }];
        write_subscription_success(
            &sub,
            &meta,
            "{}",
            &ice_config::NormalizedProfile::from_nodes_only(nodes),
        )
        .unwrap();
        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();

        fn direct_only_tags(paths: &AppPaths) -> Vec<String> {
            let config: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(paths.config()).unwrap()).unwrap();
            config["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|o| o["tag"].as_str().map(String::from))
                .collect()
        }

        ice_engine::set_enabled(&sub, id, false).unwrap();
        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();
        assert_eq!(
            direct_only_tags(&paths),
            ["direct", "block"],
            "no active subscription falls back to direct-only config"
        );

        ice_engine::set_enabled(&sub, id, true).unwrap();
        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();
        assert_ne!(direct_only_tags(&paths), ["direct", "block"]);

        ice_engine::remove_subscription(&sub, id).unwrap();
        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();
        assert_eq!(
            direct_only_tags(&paths),
            ["direct", "block"],
            "all subscriptions removed falls back to direct-only config"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn proxy_apply_failed_after_reload_returns_core_reloaded_code() {
        let paths = temp_app("proxy-reload-fail");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_ok();
        let good = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &good).unwrap();

        let proxy = TrackProxy {
            fail_apply: Cell::new(true),
            ..TrackProxy::default()
        };
        let new_settings = settings_with_other_mixed_port(&settings);
        let err = orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &new_settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .expect_err("proxy apply after reload");
        assert_eq!(err.code, "proxy.apply_failed_core_reloaded");
        assert!(err.message.contains(&new_settings.mixed_port.to_string()));
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn port_change_aborts_when_pre_restore_fails() {
        let paths = temp_app("restore-before-apply");
        seed_one_node(&paths);
        let settings = test_settings();
        let start_proxy = TrackProxy::default();
        let mut core = mock_core_ok();
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();
        orchestrate_enable_system_proxy(&paths, &settings, &core, &start_proxy).unwrap();
        assert_eq!(start_proxy.apply_calls.get(), 1);

        let sync_proxy = TrackProxy {
            fail_restore: Cell::new(true),
            ..TrackProxy::default()
        };
        let new_settings = settings_with_other_mixed_port(&settings);
        let err = orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &new_settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &sync_proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .expect_err("restore before re-apply");
        assert_eq!(err.code, "proxy.restore_failed");
        assert_eq!(
            sync_proxy.apply_calls.get(),
            0,
            "must not apply after restore fail"
        );
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn reload_failure_restores_config_from_bak() {
        let paths = temp_app("config-bak-rollback");
        seed_one_node(&paths);
        let settings = test_settings();
        let mut core = mock_core_reload_restart_fail();
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_start(
            &paths,
            &settings,
            &mut core,
            bin.clone(),
            CaptureIntent::Diagnostic,
        )
        .unwrap();

        let before: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        assert_eq!(before["inbounds"][0]["listen_port"], settings.mixed_port);

        let new_settings = settings_with_other_mixed_port(&settings);
        let err = orchestrate_apply(RuntimeOp {
            app_paths: &paths,
            settings: &new_settings,
            previous_settings: &settings,
            core: &mut core,
            proxy: &proxy,
            binary: bin,
            capture_intent: CaptureIntent::Diagnostic,
        })
        .expect_err("reload restart fail");
        assert_eq!(err.code, "core.healthcheck_failed");

        let after: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        assert_eq!(
            after["inbounds"][0]["listen_port"], settings.mixed_port,
            "config.json should roll back to .bak after reload failure"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn generate_config_reconciles_stale_selected_tag_on_disk() {
        let paths = temp_app("reconcile-tag");
        seed_one_node(&paths);
        let settings_path = paths.settings();
        let stale = AppSettings {
            selected_tag: Some("removed-node".into()),
            ..AppSettings::default()
        };
        ice_config::save_settings(&settings_path, &stale).unwrap();

        generate_config(&paths, &stale, CaptureIntent::Diagnostic).unwrap();

        let on_disk = ice_config::load_settings(&settings_path).unwrap();
        assert_eq!(on_disk.selected_tag.as_deref(), Some("n1"));
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn generate_config_skips_write_when_config_is_unchanged() {
        let paths = temp_app("noop-write");
        seed_one_node(&paths);
        let settings = AppSettings::default();

        assert!(
            generate_config(&paths, &settings, CaptureIntent::Diagnostic).unwrap(),
            "first build must write"
        );
        assert!(
            !paths.config_bak().exists(),
            "first write has no previous config to back up"
        );

        assert!(
            !generate_config(&paths, &settings, CaptureIntent::Diagnostic).unwrap(),
            "identical rebuild must be detected as a no-op"
        );
        assert!(
            !paths.config_bak().exists(),
            "no-op must not rotate config.json.bak"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn patch_selected_tag_default_updates_flat_proxy_selector() {
        let paths = temp_app("patch-flat");
        seed_one_node(&paths);
        let settings = AppSettings::default();
        generate_config(&paths, &settings, CaptureIntent::Diagnostic).unwrap();

        // Flat profile: the injected `proxy` selector carries the default.
        assert!(
            patch_selected_tag_default(&paths, "proxy", "n1").unwrap(),
            "flat selector must be patchable"
        );
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        let proxy = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tag"] == "proxy")
            .unwrap();
        assert_eq!(proxy["default"], "n1");

        // Unknown selector / non-member tag signal a rebuild fallback.
        assert!(!patch_selected_tag_default(&paths, "missing", "n1").unwrap());
        assert!(!patch_selected_tag_default(&paths, "proxy", "not-a-member").unwrap());
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn patch_selected_tag_default_updates_group_selector() {
        let paths = temp_app("patch-group");
        let sub = SubscriptionPaths::from_app(&paths);
        let id = Uuid::new_v4();
        let meta = SubscriptionMeta {
            id,
            name: "g".into(),
            url: "https://example.com/s".into(),
            active: true,
            format: SubscriptionFormat::SingBox,
            node_count: 2,
            group_count: 1,
            rule_count: 0,
            has_dns: false,
            parse_warnings: vec![],
            last_updated: None,
            last_error: None,
            etag: None,
            last_modified: None,
            fetched_as: None,
            userinfo: None,
            provider_info: vec![],
            auto_update: false,
            auto_update_interval: None,
            source: ice_engine::SubscriptionSource::Remote,
        };
        let profile = ice_config::NormalizedProfile {
            nodes: vec![
                NO {
                    tag: "n1".into(),
                    outbound: std::sync::Arc::new(serde_json::json!({"type":"socks","tag":"n1"})),
                },
                NO {
                    tag: "n2".into(),
                    outbound: std::sync::Arc::new(serde_json::json!({"type":"socks","tag":"n2"})),
                },
            ],
            groups: vec![NO {
                tag: "Proxies".into(),
                outbound: std::sync::Arc::new(serde_json::json!({
                    "type": "selector",
                    "tag": "Proxies",
                    "outbounds": ["n1", "n2"],
                })),
            }],
            route: Default::default(),
            dns: None,
            default_outbound: Some("Proxies".into()),
            parse_stats: Default::default(),
        };
        write_subscription_success(&sub, &meta, "{}", &profile).unwrap();
        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();

        assert!(
            patch_selected_tag_default(&paths, "Proxies", "n2").unwrap(),
            "group selector must be patchable"
        );
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        let group = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tag"] == "Proxies")
            .unwrap();
        assert_eq!(group["default"], "n2");
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn generate_config_groups_only_profile_falls_back_to_direct_only() {
        let paths = temp_app("groups-only");
        let sub = SubscriptionPaths::from_app(&paths);
        let id = Uuid::new_v4();
        let meta = SubscriptionMeta {
            id,
            name: "groups-only".into(),
            url: "https://example.com/s".into(),
            active: true,
            format: SubscriptionFormat::Clash,
            node_count: 0,
            group_count: 1,
            rule_count: 0,
            has_dns: false,
            parse_warnings: vec![],
            last_updated: None,
            last_error: None,
            etag: None,
            last_modified: None,
            fetched_as: None,
            userinfo: None,
            provider_info: vec![],
            auto_update: false,
            auto_update_interval: None,
            source: ice_engine::SubscriptionSource::Remote,
        };
        let profile = ice_config::NormalizedProfile {
            nodes: vec![],
            groups: vec![NO {
                tag: "Proxies".into(),
                outbound: std::sync::Arc::new(serde_json::json!({
                    "type": "selector",
                    "tag": "Proxies",
                    "outbounds": ["direct"],
                })),
            }],
            route: Default::default(),
            dns: None,
            default_outbound: Some("Proxies".into()),
            parse_stats: Default::default(),
        };
        write_subscription_success(&sub, &meta, "{}", &profile).unwrap();

        generate_config(&paths, &AppSettings::default(), CaptureIntent::Diagnostic).unwrap();
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(paths.config()).unwrap()).unwrap();
        let tags: Vec<String> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["tag"].as_str().map(String::from))
            .collect();
        assert_eq!(
            tags,
            ["direct", "block"],
            "groups-only profile must fall back to direct-only config"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    // --- Slice 4c: mode switch (capability-gate fast path + rebuild/reload fallback) ---

    fn start_running(
        paths: &AppPaths,
        settings: &AppSettings,
        reloader: &MockReloader,
    ) -> CoreController<MockSpawner, ImmediateHealthProbe> {
        let mut core = mock_core_with_reloader(reloader.clone());
        let bin = marker_bin(paths);
        orchestrate_start(paths, settings, &mut core, bin, CaptureIntent::Diagnostic).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);
        core
    }

    #[test]
    fn set_mode_running_patches_and_does_not_reload() {
        // Exercises the forward-compatible PATCH capability gate in isolation: this mock
        // applies the PATCH (the pinned core never does — its runtime mode-list is
        // `[<default_mode>]` — so in production this branch is never taken and every mode
        // switch reloads). The gate is kept so a future core that accepts live switches
        // activates without code changes.
        let paths = temp_app("mode-patch");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let previous = test_settings();
        let mut core = start_running(&paths, &previous, &reloader);
        assert!(
            running_config_supports_clash_mode(&paths),
            "generated config must carry clash_mode rules"
        );

        let server = MockClashApi::start(204, "Rule");
        let settings = AppSettings {
            clash_api_port: server.addr.port(),
            proxy_mode: ProxyMode::Global,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut true,
        )
        .unwrap();

        assert_eq!(
            reloader.call_count(),
            0,
            "capability-gate fast path must not reload (mock applies the PATCH)"
        );
        std::thread::sleep(Duration::from_millis(100));
        let reqs = server.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected PATCH then verification GET");
        assert_eq!(reqs[0].method, "PATCH");
        assert_eq!(reqs[0].path, "/configs");
        let body: serde_json::Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(body["mode"], "Global");
        assert_eq!(reqs[1].method, "GET");
        assert_eq!(reqs[1].path, "/configs");
        assert_eq!(
            proxy.apply_calls.get(),
            0,
            "no system proxy churn on mode switch"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn set_mode_running_patch_failure_falls_back_to_reload() {
        let paths = temp_app("mode-patch-fail");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let previous = test_settings();
        let mut core = start_running(&paths, &previous, &reloader);

        let server = MockClashApi::start(400, "Rule");
        let settings = AppSettings {
            clash_api_port: server.addr.port(),
            proxy_mode: ProxyMode::Direct,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut true,
        )
        .unwrap();

        assert_eq!(
            reloader.call_count(),
            1,
            "PATCH failure must fall back to the rebuild + reload path"
        );
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn set_mode_running_silently_ignored_patch_falls_back_to_reload() {
        let paths = temp_app("mode-patch-ignored");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let previous = test_settings();
        let mut core = start_running(&paths, &previous, &reloader);

        // 2xx PATCH that the core silently ignores (mock never applies the mode).
        let server = MockClashApi::start_with_ignored_patch(204, "Rule");
        let settings = AppSettings {
            clash_api_port: server.addr.port(),
            proxy_mode: ProxyMode::Global,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut true,
        )
        .unwrap();

        assert_eq!(
            reloader.call_count(),
            1,
            "a 2xx PATCH that does not change the mode must fall back to the rebuild + reload path"
        );
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn failed_probe_is_remembered_and_skips_future_patches() {
        let paths = temp_app("mode-probe-once");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let previous = test_settings();
        let mut core = start_running(&paths, &previous, &reloader);

        let server = MockClashApi::start(400, "Rule");
        let settings = AppSettings {
            clash_api_port: server.addr.port(),
            proxy_mode: ProxyMode::Global,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        let mut live_mode_ok = true;
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin.clone(),
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut live_mode_ok,
        )
        .unwrap();
        assert!(
            !live_mode_ok,
            "a failed probe must flip the caller's capability cache"
        );
        let after_first = server.requests.lock().unwrap().len();
        assert_eq!(after_first, 1, "one PATCH attempt on the first switch");

        // Second switch with the remembered negative: no further HTTP roundtrips.
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut live_mode_ok,
        )
        .unwrap();
        assert_eq!(
            server.requests.lock().unwrap().len(),
            after_first,
            "remembered failure must skip the PATCH probe entirely"
        );
        assert_eq!(
            reloader.call_count(),
            1,
            "first switch reloads; the second is config-identical and skipped (no-op apply)"
        );
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn set_mode_running_old_style_config_reloads_once() {
        let paths = temp_app("mode-old-config");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let previous = test_settings();
        let mut core = start_running(&paths, &previous, &reloader);

        // Simulate a pre-Slice 4c config: rules present but no clash_mode rule.
        ice_config::write_json_atomic(
            &paths.config(),
            &serde_json::json!({
                "route": {
                    "final": "proxy",
                    "rules": [ { "domain_suffix": ["keep.com"], "outbound": "direct" } ]
                }
            }),
        )
        .unwrap();
        assert!(!running_config_supports_clash_mode(&paths));

        let settings = AppSettings {
            proxy_mode: ProxyMode::Global,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut true,
        )
        .unwrap();

        assert_eq!(
            reloader.call_count(),
            1,
            "first switch on an old-style config must rebuild + reload"
        );
        assert!(
            running_config_supports_clash_mode(&paths),
            "rebuild must regenerate a clash_mode config"
        );
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn set_mode_stopped_persists_without_patch_or_reload() {
        let paths = temp_app("mode-stopped");
        seed_one_node(&paths);
        let reloader = MockReloader::default();
        let mut core = mock_core_with_reloader(reloader.clone());
        assert_eq!(core.state().status, CoreStatus::Stopped);

        let previous = test_settings();
        let settings = AppSettings {
            proxy_mode: ProxyMode::Global,
            ..previous.clone()
        };
        let proxy = TrackProxy::default();
        let bin = marker_bin(&paths);
        orchestrate_set_proxy_mode(
            RuntimeOp {
                app_paths: &paths,
                settings: &settings,
                previous_settings: &previous,
                core: &mut core,
                proxy: &proxy,
                binary: bin,
                capture_intent: CaptureIntent::Diagnostic,
            },
            &mut true,
        )
        .unwrap();

        assert_eq!(reloader.call_count(), 0);
        assert_eq!(core.state().status, CoreStatus::Stopped);
        let _ = fs::remove_dir_all(paths.root());
    }
}
