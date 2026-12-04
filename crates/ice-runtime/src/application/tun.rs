// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// Home "Retry recovery" and MCP `recover_tun`: on-demand retry of TUN recovery
/// (`docs/tun.md`). Runs the journal recovery driver under the
/// orchestration lock; never enables capture. Returns the warnings left when
/// cleanup is still uncertain.
pub fn recover_tun_use_case(
    app: &impl AppHost,
    state: &AppState,
) -> Result<Vec<UiMessage>, AppError> {
    let orchestrate = lock_orchestrate(state)?;
    state.capture.refresh_backend()?;
    let mut core = state.core.lock().map_err(|_| lock_poisoned("core"))?;
    let warnings = state.capture.recover(&mut **core)?;
    replace_recovery_warnings(state, warnings.clone());
    drop(core);
    drop(orchestrate);
    broadcast_state_change(app);
    Ok(warnings)
}

#[cfg(target_os = "windows")]
pub fn tun_task_paths(
    app: &impl AppHost,
    state: &AppState,
) -> Result<(PathBuf, PathBuf), AppError> {
    let resource = resource_dir(app)
        .ok_or_else(|| launcher_failed("cannot resolve the bundled resources directory"))?;
    let flat = resource.join("ice-tun-launcher.exe");
    let nested = resource.join("resources").join("ice-tun-launcher.exe");
    let launcher = if flat.is_file() {
        flat
    } else if nested.is_file() {
        nested
    } else {
        flat
    };
    let data_dir = state.paths.root().to_path_buf();
    Ok((launcher, data_dir))
}

#[cfg(target_os = "windows")]
pub fn run_elevated_launcher(launcher: &Path, args: &[String]) -> Result<(), AppError> {
    // UAC launches the GUI-subsystem ice-tun-launcher (no console). That
    // process then runs schtasks with CREATE_NO_WINDOW. Elevating cmd.exe
    // or schtasks.exe directly always flashes a black console because
    // ShellExecute cannot pass CREATE_NO_WINDOW.
    match ice_tun_sys::run_elevated_wait(launcher, args) {
        Ok(0) => Ok(()),
        Ok(code) => {
            let message = launcher_exit_message(code);
            tracing::error!(exit = code, error = %message, "TUN launcher install failed");
            Err(launcher_failed(message))
        }
        Err(err) if err.raw_os_error() == Some(1223) => Err(AppError::with_code(
            crate::windows_elevation::ERR_ELEVATION_CANCELLED,
            "the one-time TUN elevation setup was not granted; enable TUN again to retry",
        )),
        Err(err) => {
            tracing::error!(error = %err, "spawn elevated TUN launcher failed");
            Err(launcher_failed(format!(
                "spawn elevated TUN launcher: {err}"
            )))
        }
    }
}

#[cfg(target_os = "windows")]
fn launcher_failed(message: impl Into<String>) -> AppError {
    AppError::with_code(ErrorCode::TunHelperInstallFailed, message)
}

#[cfg(target_os = "windows")]
fn last_install_error() -> Option<String> {
    ice_tun_sys::read_last_tun_install_error(&ice_tun_sys::protected_install_error_path(
        &ice_tun_sys::program_data_dir(),
    ))
}

#[cfg(target_os = "windows")]
fn launcher_exit_message(code: impl std::fmt::Display) -> String {
    let mut message = format!("the TUN launcher exited with status {code}");
    if let Some(detail) = last_install_error() {
        message = format!("{message}: {detail}");
    }
    message
}

#[cfg(target_os = "windows")]
pub fn ensure_tun_elevation_inner(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    if !ice_tun_sys::current_user_is_local_admin() {
        return Err(AppError::with_code(
            ErrorCode::TunElevationRequiresAdmin,
            "TUN capture needs the signed-in Windows user to be a member of Administrators; signing in with a different administrator at the UAC prompt will not work",
        ));
    }
    let user_sid = ice_tun_sys::current_user_sid_string()
        .ok_or_else(|| launcher_failed("cannot resolve the interactive user SID"))?;
    let (launcher, data_dir) = tun_task_paths(app, state)?;
    if !launcher.is_file() {
        return Err(launcher_failed(format!(
            "TUN task launcher not found at {} (reinstall the app)",
            launcher.display()
        )));
    }
    let core = launcher
        .parent()
        .map(|dir| dir.join("sing-box.exe"))
        .ok_or_else(|| {
            launcher_failed(format!(
                "TUN task launcher path {} has no parent",
                launcher.display()
            ))
        })?;
    if !core.is_file() {
        return Err(launcher_failed(format!(
            "TUN core binary not found at {} (reinstall the app)",
            core.display()
        )));
    }
    // Recreate when the task is missing *or* the stored pin / Command / data_dir
    // no longer matches the protected copies (app update, or a replaced binary).
    if ice_tun_sys::tun_task_exists()
        && ice_tun_sys::tun_task_pin_matches(&launcher, Some(&data_dir))
    {
        return Ok(());
    }
    crate::helper_install::refuse_while_tun_active(state, true)?;
    let _elevation = crate::helper_install::begin_elevation()?;
    let install_args = vec![
        "--install".to_string(),
        "--data".to_string(),
        data_dir.to_string_lossy().into_owned(),
        "--user-sid".to_string(),
        user_sid,
    ];
    let create_result = if ice_tun_sys::process_is_elevated() {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new(&launcher)
            .args(&install_args)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()
            .map_err(|err| launcher_failed(format!("create the TUN scheduled task: {err}")));
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => {
                let code = status.code().unwrap_or(-1);
                let message = launcher_exit_message(code);
                tracing::error!(exit = code, error = %message, "TUN launcher install failed");
                Err(launcher_failed(message))
            }
            Err(err) => Err(err),
        }
    } else if !app.interactive_elevation() {
        Err(launcher_failed(
            "interactive UAC elevation is disabled in headless mode; run from an elevated Administrator shell or start daemon with --allow-interactive-elevation",
        ))
    } else {
        run_elevated_launcher(&launcher, &install_args)
    };
    let pin_ok = ice_tun_sys::tun_task_exists()
        && ice_tun_sys::tun_task_pin_matches(&launcher, Some(&data_dir));
    if let Err(err) = create_result {
        tracing::error!(error = %err.message, "TUN elevation setup failed");
        return Err(err);
    }
    if !pin_ok {
        let mut message =
            "the TUN scheduled task pin was not stored; enable TUN again to retry".to_string();
        if let Some(detail) = last_install_error() {
            message = format!("{message}: {detail}");
        }
        tracing::error!(error = %message, "TUN scheduled task missing or pin not persisted after the setup run");
        return Err(launcher_failed(message));
    }
    reset_tun_task_cache(state);
    state.capture.refresh_backend()?;
    tracing::info!("TUN scheduled task installed (one-time elevation complete)");
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn ensure_tun_elevation_inner(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    crate::helper_install::refresh_helper_if_stale(app, state)
}

#[cfg(target_os = "windows")]
pub fn remove_tun_elevation_inner(app: &impl AppHost, state: &AppState) -> Result<(), AppError> {
    crate::helper_install::refuse_while_tun_active(state, false)?;
    let _elevation = crate::helper_install::begin_elevation()?;
    let (launcher, _) = tun_task_paths(app, state)?;
    if !ice_tun_sys::tun_task_exists() && !launcher.is_file() {
        return Ok(());
    }
    if !launcher.is_file() {
        return Err(launcher_failed(format!(
            "TUN task exists but the launcher is missing at {} (reinstall the app)",
            launcher.display()
        )));
    }
    let args = vec!["--delete-task".to_string()];
    if ice_tun_sys::process_is_elevated() {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new(&launcher)
            .args(&args)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()
            .map_err(|err| launcher_failed(format!("delete the TUN scheduled task: {err}")))?;
        if !status.success() {
            return Err(launcher_failed(
                "the TUN scheduled task could not be deleted",
            ));
        }
    } else if !app.interactive_elevation() {
        return Err(launcher_failed(
            "interactive UAC elevation is disabled in headless mode; run from an elevated Administrator shell or start daemon with --allow-interactive-elevation",
        ));
    } else {
        run_elevated_launcher(&launcher, &args)?;
    }
    reset_tun_task_cache(state);
    state.capture.refresh_backend()?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn remove_tun_elevation_inner(_app: &impl AppHost, _state: &AppState) -> Result<(), AppError> {
    Ok(())
}
