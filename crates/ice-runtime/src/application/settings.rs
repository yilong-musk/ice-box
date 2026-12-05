// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[derive(Deserialize)]
pub struct SetProxyModeRequest {
    /// `"rule"` | `"global"` | `"direct"`.
    pub mode: String,
}

/// Persist-only: the exit probe is a privacy/UI preference. It is not part of
/// the sing-box runtime config, so changing it must never apply or reload the
/// live core (including a TUN stop/reconfigure/start transition).
pub fn only_probe_exit_ip_changed(previous: &AppSettings, next: &AppSettings) -> bool {
    let mut left = previous.clone();
    let mut right = next.clone();
    left.probe_exit_ip = false;
    right.probe_exit_ip = false;
    left == right && previous.probe_exit_ip != next.probe_exit_ip
}

/// Persist-only: the menu-bar item is drawn by the tray watchdog, which reads
/// `settings.json` every second, so this needs no runtime-config apply.
pub fn only_tray_display_mode_changed(previous: &AppSettings, next: &AppSettings) -> bool {
    let mut left = previous.clone();
    let mut right = next.clone();
    left.tray_display_mode = TrayDisplayMode::IconAndSpeed;
    right.tray_display_mode = TrayDisplayMode::IconAndSpeed;
    left == right && previous.tray_display_mode != next.tray_display_mode
}

pub fn parse_proxy_mode(mode: &str) -> Result<ProxyMode, AppError> {
    match mode {
        "rule" => Ok(ProxyMode::Rule),
        "global" => Ok(ProxyMode::Global),
        "direct" => Ok(ProxyMode::Direct),
        other => Err(AppError::new(
            ErrorCode::ConfigInvalid,
            format!("unknown proxy mode: {other}"),
        )),
    }
}

fn sync_capture_after_reload_failure(state: &AppState) {
    if state.capture.active_backend() == TrafficCapture::SystemProxy
        && !proxy_backup_indicates_ownership(&state.paths.proxy_backup())
    {
        let _ = state.capture.set_inactive_after_proxy_restore();
    }
    if let Ok(mut cache) = state.proxy_applied_cache.lock() {
        *cache = None;
    }
}

pub fn set_proxy_mode_inner(
    app: &impl AppHost,
    state: &AppState,
    req: SetProxyModeRequest,
) -> Result<(), AppError> {
    let mode = parse_proxy_mode(&req.mode)?;
    apply_proxy_mode(app, state, mode)
}

/// Persist + apply a routing mode. Shared by the IPC command and the tray menu
/// so both paths run the same lock/rollback sequence.
pub fn apply_proxy_mode(
    app: &impl AppHost,
    state: &AppState,
    mode: ProxyMode,
) -> Result<(), AppError> {
    let _orch = lock_orchestrate(state)?;
    let previous = current_settings(&state.paths)?;
    if previous.proxy_mode == mode {
        return Ok(());
    }
    let mut settings = previous.clone();
    settings.proxy_mode = mode;
    persist_settings(&state.paths.settings(), &settings, host_platform())?;
    let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
    let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
    let tun_active = state.capture.active_backend() == TrafficCapture::Tun;
    let result = if !tun_active && core.state().status != CoreStatus::Running {
        Ok(())
    } else {
        match binary_for(app) {
            Err(err) => Err(err),
            Ok(binary) => {
                let mut live_mode_ok = *state
                    .clash_live_mode_cache
                    .lock()
                    .map_err(|_| lock_poisoned("clash_live_mode_cache"))?;
                let res = orchestrate_set_proxy_mode_with_apply(
                    RuntimeOp {
                        app_paths: &state.paths,
                        settings: &settings,
                        previous_settings: &previous,
                        core: &mut **core,
                        proxy: proxy.as_ref(),
                        binary,
                        capture_intent: state.capture.apply_intent(),
                    },
                    &mut live_mode_ok,
                    |op| {
                        if tun_active {
                            // Close `/traffic` before stopping the elevated core
                            // so macOS loopback does not linger in CLOSE_WAIT.
                            detach_traffic(state);
                            // The rebuild + reload fallback cannot signal the elevated
                            // core; route it through the capture controller so TUN health
                            // is re-verified and failures fall back to disable/re-apply.
                            state.capture.apply_while_tun_active(
                                op.settings,
                                op.previous_settings,
                                op.core,
                                op.proxy,
                                op.binary,
                            )
                        } else {
                            let apply_res = orchestrate_apply_with_cache(
                                op,
                                Some(state.profile_parse_cache.as_ref()),
                            );
                            if apply_res.is_err() {
                                sync_capture_after_reload_failure(state);
                            }
                            apply_res
                        }
                    },
                );
                // Remember the probe outcome (one PATCH attempt per process; a core that
                // honors it keeps the fast path, one that ignores it skips future probes).
                if let Ok(mut cache) = state.clash_live_mode_cache.lock() {
                    *cache = live_mode_ok;
                }
                res
            }
        }
    };
    let running = core.state().status == CoreStatus::Running;
    drop(proxy);
    drop(core);
    if running {
        let target = if result.is_ok() { &settings } else { &previous };
        let _ = attach_traffic(state, target);
    } else {
        detach_traffic(state);
    }
    drop(_orch);
    // The mode is persisted before the apply, so the window must re-read even
    // when the apply failed (the Home selector refreshes on failure too).
    broadcast_state_change(app);
    result
}

/// Apply after a settings / subscription mutation. `generate_config` falls back
/// to a direct-only config when no subscription exists, so this always writes a
/// valid config.json (and reloads while Running). The capture intent comes
/// from the runtime controller, never from `tun.enabled` alone.
///
/// While TUN capture is active the apply is routed through the capture
/// controller: the elevated core cannot be signalled by the app, so the
/// controller runs the stop/reconfigure/start sequence and re-verifies TUN
/// health instead of a plain `core.reload()`.
pub fn apply_after_change(
    app: &impl AppHost,
    state: &AppState,
    settings: &AppSettings,
    previous_settings: &AppSettings,
) -> Result<(), AppError> {
    let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
    let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;

    let apply_result = if state.capture.active_backend() == TrafficCapture::Tun {
        let binary = binary_for(app)?;
        detach_traffic(state);
        state.capture.apply_while_tun_active(
            settings,
            previous_settings,
            &mut **core,
            proxy.as_ref(),
            binary,
        )
    } else {
        // Resolve the core binary only when a live reload could happen; a
        // stopped core still regenerates config.json without needing sing-box
        // on disk.
        let binary = if core.state().status == CoreStatus::Running {
            binary_for(app)?
        } else {
            std::path::PathBuf::new()
        };
        let res = orchestrate_apply_with_cache(
            RuntimeOp {
                app_paths: &state.paths,
                settings,
                previous_settings,
                core: &mut **core,
                proxy: proxy.as_ref(),
                binary,
                capture_intent: state.capture.apply_intent(),
            },
            Some(state.profile_parse_cache.as_ref()),
        );
        if res.is_err() {
            sync_capture_after_reload_failure(state);
        } else if let Ok(mut cache) = state.proxy_applied_cache.lock() {
            *cache = None;
        }
        res
    };
    let running = core.state().status == CoreStatus::Running;
    drop(proxy);
    drop(core);
    match apply_result {
        Ok(()) => {
            if running {
                attach_traffic(state, settings)?;
            } else {
                detach_traffic(state);
            }
            Ok(())
        }
        Err(err) => {
            if running {
                let _ = attach_traffic(state, previous_settings);
            } else {
                detach_traffic(state);
            }
            Err(err)
        }
    }
}

pub fn apply_after_subscription_change(
    app: &impl AppHost,
    state: &AppState,
    settings: &AppSettings,
) -> Option<AppError> {
    match apply_after_change(app, state, settings, settings) {
        Ok(()) => None,
        Err(err) => {
            tracing::warn!(code = %err.code, error = %err.message, "apply after subscription change failed");
            Some(err)
        }
    }
}

pub fn attach_apply_warning(value: &mut serde_json::Value, warning: Option<AppError>) {
    if let Some(w) = warning {
        value["apply_warning"] = serde_json::json!({
            "code": w.code,
            "message": w.message,
        });
    }
}

/// True when `check_app_updates` is the only field that changed between two
/// settings snapshots (persisted without reloading or restarting the core).
pub fn only_check_app_updates_changed(previous: &AppSettings, next: &AppSettings) -> bool {
    let mut left = previous.clone();
    let mut right = next.clone();
    left.check_app_updates = true;
    right.check_app_updates = true;
    left == right && previous.check_app_updates != next.check_app_updates
}

pub fn save_settings_inner(
    app: &impl AppHost,
    state: &AppState,
    patch: SettingsPatch,
) -> Result<(), AppError> {
    save_settings_inner_with_autostart(app, state, patch, crate::autostart::set_enabled)
}

pub(super) fn save_settings_inner_with_autostart(
    app: &impl AppHost,
    state: &AppState,
    patch: SettingsPatch,
    sync_autostart: impl FnOnce(bool) -> Result<(), String>,
) -> Result<(), AppError> {
    let _orch = lock_orchestrate(state)?;
    let previous = current_settings(&state.paths)?;
    // Home start/stop own `proxy_service_enabled`; Settings omits it so a
    // form save cannot clobber on/off. An explicit patch field exists for
    // dedicated callers.
    let mut settings = previous.apply_patch(&patch);
    // The Clash API port has no Settings field; when a new mixed port lands
    // on it, move the Clash API instead of rejecting a value the user cannot
    // see. The apply below then restarts the core on the new pair.
    if settings.mixed_port == settings.clash_api_port {
        settings.clash_api_port =
            ice_core::pick_free_clash_api_port(&settings.clash_api_listen, settings.mixed_port)?;
    }
    settings.validate_for(host_platform())?;
    // The login item is an OS registration independent of the sing-box runtime
    // config. Handle it before every save path, including patches that also
    // change runtime fields. The OS write must succeed before settings.json
    // records the new state.
    let mut previous_for_apply = previous.clone();
    if previous.launch_at_login != settings.launch_at_login {
        if !state.capabilities.launch_at_login_supported {
            return Err(AppError::new(
                ErrorCode::AutostartFailed,
                "launch at login is not supported in headless mode",
            ));
        }
        sync_autostart(settings.launch_at_login)
            .map_err(|err| AppError::new(ErrorCode::AutostartFailed, err))?;
        // Remove the login-item delta from the runtime change classification.
        // A combined persist-only change must not reload a live core merely
        // because this OS-only field was in the same patch.
        previous_for_apply.launch_at_login = settings.launch_at_login;
    }
    if previous_for_apply == settings {
        persist_settings(&state.paths.settings(), &settings, host_platform())?;
        return Ok(());
    }
    let active = state.capture.active_backend();
    let tun_desire_changed = previous_for_apply.tun.enabled != settings.tun.enabled;
    // `tun.enabled` alone with no active backend is the next-start desire and
    // only needs to be persisted. A combined patch still falls through so the
    // normal apply below handles its other fields.
    if tun_desire_changed && active == TrafficCapture::Inactive {
        if only_tun_enabled_changed(&previous_for_apply, &settings) {
            persist_settings(&state.paths.settings(), &settings, host_platform())?;
            return Ok(());
        }
    } else if tun_desire_changed {
        // A `tun.enabled` change while a backend is live is transactional even
        // when the patch touches other fields: a combined save would otherwise
        // bypass the switch and rebuild TUN from a candidate whose desire is
        // off. The candidate keeps the running service on and folds the flag
        // into the same transition.
        let mut committed = settings.clone();
        committed.proxy_service_enabled = true;
        if committed.tun.enabled {
            // Elevation (helper install/refresh, Windows task setup) is a UI
            // step run before this save; never prompt while holding
            // `orchestrate`. Only pick up a helper/task installed just now.
            state.capture.refresh_backend()?;
        }
        let binary = binary_for(app)?;
        detach_traffic(state);
        let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
        let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
        let transition_res = state.capture.transition_tun_settings(
            &previous_for_apply,
            &committed,
            &mut **core,
            proxy.as_ref(),
            binary,
        );
        let running = core.state().status == CoreStatus::Running;
        drop(proxy);
        drop(core);
        if let Ok(mut cache) = state.proxy_applied_cache.lock() {
            *cache = None;
        }
        match transition_res {
            Ok(true) => {
                clear_transient_recovery_warnings(state);
                if previous_for_apply.probe_exit_ip != committed.probe_exit_ip {
                    super::exit_probe::clear();
                }
                if running {
                    attach_traffic(state, &committed)?;
                } else {
                    detach_traffic(state);
                }
                drop(_orch);
                broadcast_state_change(app);
                return Ok(());
            }
            Ok(false) => {
                clear_transient_recovery_warnings(state);
                if previous_for_apply.probe_exit_ip != committed.probe_exit_ip {
                    super::exit_probe::clear();
                }
                let res = apply_after_change(app, state, &committed, &previous_for_apply);
                drop(_orch);
                broadcast_state_change(app);
                return res;
            }
            Err(err) => {
                if running {
                    let _ = attach_traffic(state, &previous_for_apply);
                } else {
                    detach_traffic(state);
                }
                drop(_orch);
                broadcast_state_change(app);
                return Err(err);
            }
        }
    }
    if only_check_app_updates_changed(&previous_for_apply, &settings) {
        persist_settings(&state.paths.settings(), &settings, host_platform())?;
        return Ok(());
    }
    if only_probe_exit_ip_changed(&previous_for_apply, &settings) {
        persist_settings(&state.paths.settings(), &settings, host_platform())?;
        // Drop any existing sample and invalidate an in-flight fetch so turning
        // privacy probes off takes effect immediately.
        super::exit_probe::clear();
        return Ok(());
    }
    if only_tray_display_mode_changed(&previous_for_apply, &settings) {
        persist_settings(&state.paths.settings(), &settings, host_platform())?;
        return Ok(());
    }
    // Live TUN topology reconfigure (addresses / MTU / stack / …) while
    // TUN capture stays the active backend. Enabled flips never belong
    // here — they were handled above.
    let tun_transition = active == TrafficCapture::Tun
        && previous_for_apply.tun.enabled
        && settings.tun.enabled
        && tun_topology_changed(&previous_for_apply.tun, &settings.tun);
    if tun_transition {
        // Serialized topology apply (`docs/tun.md`): the pending record is
        // committed only after the requested backend is healthy.
        let binary = binary_for(app)?;
        detach_traffic(state);
        let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
        let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
        let transition_res = state.capture.transition_tun_settings(
            &previous_for_apply,
            &settings,
            &mut **core,
            proxy.as_ref(),
            binary,
        );
        let running = core.state().status == CoreStatus::Running;
        drop(proxy);
        drop(core);
        match transition_res {
            Ok(_) => {
                if previous_for_apply.probe_exit_ip != settings.probe_exit_ip {
                    super::exit_probe::clear();
                }
                if running {
                    attach_traffic(state, &settings)?;
                } else {
                    detach_traffic(state);
                }
                drop(_orch);
                broadcast_state_change(app);
                Ok(())
            }
            Err(err) => {
                if running {
                    let _ = attach_traffic(state, &previous_for_apply);
                } else {
                    detach_traffic(state);
                }
                drop(_orch);
                broadcast_state_change(app);
                Err(err)
            }
        }
    } else if active == TrafficCapture::Tun {
        // Commit settings.json only after TUN re-apply succeeds so a failed
        // apply that rolls back to `previous_for_apply` never leaves stale
        // settings persisted on disk.
        let res = apply_after_change(app, state, &settings, &previous_for_apply);
        if res.is_ok() {
            if let Err(commit_err) =
                persist_settings(&state.paths.settings(), &settings, host_platform())
            {
                let rollback_res = apply_after_change(app, state, &previous_for_apply, &settings);
                drop(_orch);
                broadcast_state_change(app);
                return match rollback_res {
                    Ok(()) => Err(commit_err),
                    Err(rollback_err) => Err(AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!(
                            "settings commit failed ({commit_err}) and TUN rollback failed ({rollback_err})"
                        ),
                    )),
                };
            }
            if previous_for_apply.probe_exit_ip != settings.probe_exit_ip {
                super::exit_probe::clear();
            }
        }
        drop(_orch);
        broadcast_state_change(app);
        res
    } else {
        persist_settings(&state.paths.settings(), &settings, host_platform())?;
        if previous_for_apply.probe_exit_ip != settings.probe_exit_ip {
            super::exit_probe::clear();
        }
        let res = apply_after_change(app, state, &settings, &previous_for_apply);
        drop(_orch);
        broadcast_state_change(app);
        res
    }
}
