// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::path::PathBuf;

fn ensure_start_is_allowed(state: &AppState) -> Result<(), AppError> {
    if state.shutdown_requested.load(Ordering::SeqCst) {
        return Err(AppError::new(
            ErrorCode::CoreInvalidState,
            "the application is shutting down",
        ));
    }
    Ok(())
}

/// Start the core process. Callers that already hold `orchestrate` skip
/// the orchestrate lock.
pub fn start_core_inner(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    ensure_start_is_allowed(state)?;
    let mut settings = current_settings(&state.paths)?;
    {
        let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
        if core.state().status != CoreStatus::Running {
            // The Clash API port is app-owned: hop off a port another
            // program grabbed before the core tries (and fails) to bind it.
            settings = ensure_clash_api_port_available(&state.paths, settings)?;
            // Do not hold `proxy` across spawn + healthcheck; start never applies OS proxy.
            let binary = binary_for(app)?;
            state
                .capture
                .release_ports_before_start(&settings, &binary)?;
            let _ = orchestrate_start_with_cache(
                &state.paths,
                &settings,
                &mut **core,
                binary,
                CaptureIntent::Diagnostic,
                Some(state.profile_parse_cache.as_ref()),
            )?;
            clear_transient_recovery_warnings(state);
        }
    }
    attach_traffic(state, &settings)?;
    Ok(())
}

/// Start proxy service: ensure core is running on the Diagnostic config, then
/// start the configured capture backend (system proxy or TUN, `docs/tun.md`).
pub fn start_service(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    ensure_start_is_allowed(state)?;
    // Wait for `auto_start_on_launch` (including any stale helper refresh
    // outside `orchestrate`) before racing recovery or core startup.
    {
        let _bootstrap = state
            .launch_bootstrap_lock
            .lock()
            .map_err(|_| lock_poisoned("launch bootstrap"))?;
    }
    ensure_start_is_allowed(state)?;
    // Run interactive elevation (Windows scheduled-task setup or macOS/Linux
    // stale helper refresh) outside `orchestrate` so quit and status reads stay
    // responsive while an OS authorization dialog is open.
    let mut tun_elevation_checked = false;
    let (_orch, mut settings) = loop {
        if !tun_elevation_checked && current_settings(&state.paths)?.tun.enabled {
            ensure_tun_elevation_inner(app, state)?;
            tun_elevation_checked = true;
        }
        let orch = lock_orchestrate(state)?;
        ensure_start_is_allowed(state)?;
        let settings = current_settings(&state.paths)?;
        if settings.tun.enabled && !tun_elevation_checked {
            drop(orch);
            continue;
        }
        break (orch, settings);
    };
    {
        let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
        if core.state().status != CoreStatus::Running {
            // The Clash API port is app-owned: hop off a port another
            // program grabbed before the core tries (and fails) to bind it.
            settings = ensure_clash_api_port_available(&state.paths, settings)?;
            let binary = binary_for(app)?;
            // The previous TUN core may be gone while its wildcard port is
            // still inside the kernel close window. Wait that out here; a
            // foreign holder still fails immediately.
            state
                .capture
                .release_ports_before_start(&settings, &binary)?;
            let _ = orchestrate_start_with_cache(
                &state.paths,
                &settings,
                &mut **core,
                binary,
                CaptureIntent::Diagnostic,
                Some(state.profile_parse_cache.as_ref()),
            )?;
            clear_transient_recovery_warnings(state);
        }
    }
    if settings.tun.enabled {
        // Elevation setup ran outside `orchestrate` above; refresh the backend
        // to pick up any newly installed helper/task before enabling TUN.
        state.capture.refresh_backend()?;
        // Close the /traffic stream before stopping Diagnostic so macOS
        // loopback is not left in CLOSE_WAIT for the elevated core's bind.
        detach_traffic(state);
        let binary = binary_for(app)?;
        let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
        let resolved = match state
            .capture
            .enable_tun(&settings, &mut **core, binary.clone())
        {
            Ok(resolved) => resolved,
            Err(err) => {
                let running = core.state().status == CoreStatus::Running;
                drop(core);
                if running {
                    attach_traffic(state, &settings)?;
                }
                return Err(err);
            }
        };
        // Persist the resolved interface name only after the transition is
        // healthy (`docs/tun.md` commit-after-health).
        if resolved
            .as_ref()
            .is_some_and(|name| settings.tun.interface_name.as_deref() != Some(name.as_str()))
        {
            let mut committed = settings.clone();
            committed.tun.interface_name = resolved;
            committed.proxy_service_enabled = true;
            if let Err(commit_err) =
                persist_settings(&state.paths.settings(), &committed, host_platform())
            {
                let rollback = {
                    let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
                    state.capture.disable_active_backend(
                        &settings,
                        &mut **core,
                        proxy.as_ref(),
                        binary,
                        true,
                    )
                };
                let running = core.state().status == CoreStatus::Running;
                drop(core);
                if running {
                    let _ = attach_traffic(state, &settings);
                }
                return match rollback {
                    Ok(()) => Err(commit_err),
                    Err(rollback_err) => Err(AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!(
                            "TUN interface commit failed ({commit_err}) and rollback was not verified ({rollback_err})"
                        ),
                    )),
                };
            }
        }
        clear_transient_recovery_warnings(state);
    } else {
        // System-proxy branch: exclusivity is enforced by the capture
        // controller (TUN active / preparing / stopping / recovery_required
        // all reject the enable), never inferred from `tun.enabled` alone.
        {
            let core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
            let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
            state
                .capture
                .enable_system_proxy(&settings, &**core, proxy.as_ref())?;
        }
        clear_transient_recovery_warnings(state);
        if let Ok(mut cache) = state.proxy_applied_cache.lock() {
            *cache = None;
        }
    }
    // Persist after capture is on so a crash/quit still restores next launch;
    // re-attach traffic even if the flag write fails so the live core is tracked.
    let persist_res = set_proxy_service_enabled_for(&state.paths.settings(), true, host_platform());
    let attach_res = attach_traffic(state, &settings);
    persist_res?;
    attach_res?;
    drop(_orch);
    broadcast_state_change(app);
    Ok(())
}

/// Stop the core and capture, and record that the proxy service should remain
/// off on the next launch. Unlike quit cleanup, this is an explicit user/Agent
/// stop rather than a temporary process exit.
pub fn stop_core_use_case(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    let result = stop_core_with_binary(state, binary_for(app).unwrap_or_default());
    broadcast_state_change(app);
    result
}

/// Start the core without taking over OS traffic (MCP `start_core`).
pub fn start_core_use_case(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    let orchestrate = lock_orchestrate(state)?;
    start_core_inner(app, state)?;
    drop(orchestrate);
    broadcast_state_change(app);
    Ok(())
}

pub fn stop_core_with_binary(state: &AppState, binary: PathBuf) -> Result<(), AppError> {
    state.shutdown_requested.store(true, Ordering::SeqCst);
    let result = match state.orchestrate.lock() {
        Ok(_orch) => {
            let result = crate::shutdown::graceful_stop_locked(state, binary).and_then(|()| {
                set_proxy_service_enabled_for(&state.paths.settings(), false, host_platform())
            });
            state.shutdown_requested.store(false, Ordering::SeqCst);
            result
        }
        Err(_) => {
            state.shutdown_requested.store(false, Ordering::SeqCst);
            Err(lock_poisoned("orchestrate"))
        }
    };
    result
}

/// App-launch path: reclaim leftover cores, recover crash leftovers, then
/// start the core. Capture is restored after the first UI frame via
/// [`restore_proxy_service_on_launch`].
///
/// Holds the orchestrate lock for the whole sequence so `start` / restore
/// cannot race a still-bound orphan. `orch_acquired`, when set, is signalled
/// as soon as the lock is held so `setup` can return and show the window
/// without waiting for `ps` / helper / `networksetup` work.
pub fn auto_start_on_launch(
    app: &impl AppHost,
    state: &AppState,
    orch_acquired: Option<SyncSender<()>>,
) -> Result<(), AppError> {
    // Always unblock `setup` if this worker returns or panics before the
    // handshake send below (otherwise the window never appears).
    struct Notify(Option<SyncSender<()>>);
    impl Drop for Notify {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let mut notify = Notify(orch_acquired);
    let _bootstrap = state
        .launch_bootstrap_lock
        .lock()
        .map_err(|_| lock_poisoned("launch bootstrap"))?;
    let orch = lock_orchestrate(state)?;
    if let Some(tx) = notify.0.take() {
        let _ = tx.send(());
    }
    recover_launch_leftovers(state);
    if state.shutdown_requested.load(Ordering::SeqCst) {
        return Ok(());
    }
    drop(orch);
    // Refreshing a stale helper may display a modal OS authorization dialog;
    // run it outside `orchestrate` so status reads and quit remain responsive.
    let was_stale = crate::helper_install::helper_stale(state.capture.resource_dir());
    if let Err(err) = crate::helper_install::refresh_helper_if_stale(app, state) {
        tracing::warn!(error = %err, "installed helper was not refreshed");
    }
    if state.shutdown_requested.load(Ordering::SeqCst) {
        return Ok(());
    }
    let _orch = lock_orchestrate(state)?;
    if state.shutdown_requested.load(Ordering::SeqCst) {
        return Ok(());
    }
    if was_stale
        && !crate::helper_install::helper_stale(state.capture.resource_dir())
        && state.capture.tun_status() == TunStatus::RecoveryRequired
    {
        if let Ok(mut core) = state.core.lock() {
            if let Ok(warnings) = state.capture.recover(&mut **core) {
                replace_transient_recovery_warning(state, warnings.into_iter().next());
            }
        }
    }
    start_core_inner(app, state)
}

/// Reclaim leftover sing-box processes and restore crash leftovers (system
/// proxy backup + TUN journal). Never enables capture. Caller must hold the
/// orchestrate lock so a later start cannot bind while an orphan still owns
/// the ports.
pub fn recover_launch_leftovers(state: &AppState) {
    {
        let mut core = match state.core.lock() {
            Ok(core) => core,
            Err(_) => return,
        };
        let cores = orphan_reclaim_cores();
        let core_refs: Vec<&std::path::Path> = cores.iter().map(std::path::Path::new).collect();
        if let Err(err) = core.reclaim_orphan_pid(&state.paths.pid(), &core_refs) {
            tracing::warn!(error = %err, "failed to reclaim orphan sing-box pid");
        }
    }
    // The pid file can be missing while a previous session's core is still
    // running (the app was killed mid-teardown after the pid record was
    // cleared); scan the process table for sing-box processes running this
    // installation's config and reclaim the user-owned ones, so the auto-start
    // never hits `bind: address already in use` with no way to recover.
    let reclaimed = ice_core::reclaim_orphan_cores_with_config(&state.paths.config());
    if reclaimed > 0 {
        tracing::warn!(
            reclaimed,
            "reclaimed orphan sing-box cores without a pid file"
        );
    }

    {
        let proxy = match state.proxy.lock() {
            Ok(proxy) => proxy,
            Err(_) => return,
        };
        let endpoints = current_settings(&state.paths)
            .ok()
            .map(|s| endpoints_from_settings(&s));
        match recover_if_applied_hinted(
            &state.paths.proxy_backup(),
            proxy.as_ref(),
            endpoints.as_ref(),
        ) {
            Ok(outcome) if outcome.restored() => {
                tracing::info!("restored system proxy from previous session");
                if outcome == RecoverOutcome::RestoredFromCorrupt {
                    append_recovery_warning(state, ErrorCode::ProxyBackupCorrupt.ui_message());
                }
            }
            Ok(_) => {
                tracing::debug!("no applied system proxy backup to restore");
            }
            Err(err) => {
                tracing::error!(error = %err, "system proxy crash recovery failed");
                append_recovery_warning(
                    state,
                    ErrorCode::ProxyBackupCorrupt.ui_message_detail(err.to_string()),
                );
            }
        }
    }
    // Fail-closed exclusivity: when startup proxy recovery failed, the OS
    // proxy is still applied and the app still owns it. Keep the capture
    // controller consistent with disk so TUN activation stays rejected
    // until the proxy is restored.
    if proxy_backup_indicates_ownership(&state.paths.proxy_backup()) {
        tracing::warn!(
            "system proxy backup still records applied after startup recovery; capture controller treats system proxy as the active backend"
        );
        let _ = state.capture.set_system_proxy_active();
    }

    let mut core = match state.core.lock() {
        Ok(core) => core,
        Err(_) => return,
    };
    // A leftover root-owned core from a previous session (the unprivileged
    // process could not signal it) still holds the ports; reclaim it through
    // the elevated coordinator before journal recovery so a later start /
    // re-enable never hits `bind: address already in use`.
    if let Err(err) = state.capture.reclaim_orphan_elevated_core(&mut **core) {
        tracing::warn!(error = %err, "failed to reclaim orphaned elevated core");
        append_recovery_warning(
            state,
            ice_config::UiMessage::new("recover.orphanCoreUnconfirmed")
                .with("detail", err.to_string()),
        );
    }
    match state.capture.recover(&mut **core) {
        Ok(warnings) => {
            for warning in warnings {
                append_recovery_warning(state, warning);
            }
        }
        Err(err) => {
            tracing::error!(error = %err, "startup tun recovery failed");
            append_recovery_warning(
                state,
                ice_config::UiMessage::new("recover.tunStateUnconfirmed")
                    .with("detail", err.to_string()),
            );
        }
    }
}

/// After the window's first frame: if the last session left the proxy service
/// on, enable the configured capture backend. Core auto-start may still be in
/// flight; [`start_service`] waits on the orchestrate lock and no-ops the
/// core spawn when it is already Running. StrictMode remounts are ignored.
pub fn restore_proxy_service_on_launch(
    app: &impl AppHost,
    state: &AppState,
) -> Result<(), AppError> {
    // Wait for `auto_start_on_launch` (including any stale helper refresh that
    // runs outside `orchestrate`) before checking or enabling launch capture.
    {
        let _bootstrap = state
            .launch_bootstrap_lock
            .lock()
            .map_err(|_| lock_poisoned("launch bootstrap"))?;
    }
    if !take_launch_proxy_restore(state)? {
        return Ok(());
    }
    match start_service(app, state) {
        Ok(()) => Ok(()),
        Err(err) => {
            if state.shutdown_requested.load(Ordering::SeqCst) {
                return Ok(());
            }
            append_recovery_warning(
                state,
                ice_config::UiMessage::new("recover.autoStartFailed")
                    .with("detail", err.to_string()),
            );
            Err(err)
        }
    }
}

/// Whether this process should enable capture for the post-paint restore.
pub fn take_launch_proxy_restore(state: &AppState) -> Result<bool, AppError> {
    if state.shutdown_requested.load(Ordering::SeqCst) {
        return Ok(false);
    }
    if !current_settings(&state.paths)?.proxy_service_enabled {
        return Ok(false);
    }
    if state.capture.active_backend() != TrafficCapture::Inactive {
        return Ok(false);
    }
    Ok(!state
        .launch_proxy_restore_attempted
        .swap(true, Ordering::SeqCst))
}

/// Stop proxy service: disable whichever capture backend is active. The IPC
/// name is retained for compatibility (`docs/tun.md`); it restores the OS
/// proxy for the system-proxy backend (the core keeps running) and releases
/// TUN capture. TUN teardown already stops the elevated core, so the
/// app-managed core is deliberately not restarted afterwards: doing that
/// races the elevated core's port release and surfaces `core.spawn_failed`
/// when the user only asked to stop the service. The next `start` brings the
/// diagnostic core back.
pub fn disable_active_backend_inner(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    let _orch = lock_orchestrate(state)?;
    let settings = current_settings(&state.paths)?;
    let binary = binary_for(app).unwrap_or_default();
    detach_traffic(state);
    let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
    let proxy = state.proxy.lock().map_err(|_| lock_poisoned("proxy"))?;
    state
        .capture
        .disable_active_backend(&settings, &mut **core, proxy.as_ref(), binary, false)?;
    set_proxy_service_enabled_for(&state.paths.settings(), false, host_platform())?;
    clear_transient_recovery_warnings(state);
    if let Ok(mut cache) = state.proxy_applied_cache.lock() {
        *cache = None;
    }
    let running = core.state().status == CoreStatus::Running;
    drop(proxy);
    drop(core);
    if running {
        attach_traffic(state, &settings)?;
    }
    drop(_orch);
    broadcast_state_change(app);
    Ok(())
}
