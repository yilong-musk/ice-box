// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl CaptureController {
    /// Mark the system proxy as the active backend after a successful apply
    /// (used by the Home start path and recovery/rollback paths).
    pub fn set_system_proxy_active(&self) -> Result<(), AppError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lock_poisoned("capture state"))?;
        inner.active = TrafficCapture::SystemProxy;
        inner.tun_status = TunStatus::Disabled;
        inner.tun_error = None;
        inner.transition_id = None;
        inner.tun_interface = None;
        inner.active_tun_dot = None;
        Ok(())
    }

    /// Release `SystemProxy` ownership in the controller after the OS proxy
    /// was restored externally (unexpected core exit, reload rollback, stop).
    pub fn set_inactive_after_proxy_restore(&self) -> Result<(), AppError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lock_poisoned("capture state"))?;
        if inner.active == TrafficCapture::SystemProxy {
            inner.active = TrafficCapture::Inactive;
            inner.tun_status = TunStatus::Disabled;
            inner.tun_error = None;
            inner.transition_id = None;
            inner.tun_interface = None;
            inner.active_tun_dot = None;
        }
        Ok(())
    }

    /// Enable the system-proxy backend while the core is Running (Home start
    /// path). Exclusivity is enforced here, never inferred from `tun.enabled`
    /// or memory alone: TUN must be fully released and no transition may be
    /// in flight; `RecoveryRequired` is fail-closed for both backends.
    pub fn enable_system_proxy(
        &self,
        settings: &AppSettings,
        core: &dyn CoreHandle,
        proxy: &dyn SystemProxy,
    ) -> Result<(), AppError> {
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            match inner.active {
                TrafficCapture::SystemProxy => return Ok(()),
                TrafficCapture::Tun => {
                    return Err(AppError::new(
                        ErrorCode::ProxyApplyFailed,
                        "TUN capture is still active; stop TUN before enabling the system proxy",
                    ));
                }
                TrafficCapture::Inactive => {}
            }
            match inner.tun_status {
                TunStatus::Preparing | TunStatus::Stopping | TunStatus::RecoveryRequired => {
                    return Err(AppError::new(
                        ErrorCode::ProxyApplyFailed,
                        format!(
                            "system proxy unavailable (TUN status {:?})",
                            inner.tun_status
                        ),
                    ));
                }
                _ => {}
            }
        }
        self.require_clean_journal_for_proxy()?;
        orchestrate_enable_system_proxy(&self.paths, settings, core, proxy)?;
        self.set_system_proxy_active()
    }

    /// System proxy is also a capture backend. It must not be enabled while a
    /// TUN journal is unreadable or non-terminal: the OS may still contain
    /// resources that the controller cannot account for.
    pub(crate) fn require_clean_journal_for_proxy(&self) -> Result<(), AppError> {
        let journal = match TunJournal::load(&self.paths.tun_state()) {
            Ok(journal) => journal,
            Err(err) => {
                let app_err = AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN journal cannot be read; recovery is required ({})",
                        err.message
                    ),
                );
                let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
                return Err(app_err);
            }
        };
        if journal.is_some_and(|journal| journal.state != JournalState::Clean) {
            let app_err = AppError::new(
                ErrorCode::TunRecoveryRequired,
                "TUN journal is not clean; run recovery before enabling system proxy",
            );
            let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
            return Err(app_err);
        }
        Ok(())
    }

    pub(crate) fn begin_transition(
        &self,
        status: TunStatus,
        transition_id: String,
    ) -> Result<(), AppError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lock_poisoned("capture state"))?;
        inner.tun_status = status;
        inner.transition_id = Some(transition_id);
        inner.tun_error = None;
        Ok(())
    }

    pub(crate) fn finish_transition(
        &self,
        active: TrafficCapture,
        status: TunStatus,
        tun_interface: Option<String>,
    ) -> Result<(), AppError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lock_poisoned("capture state"))?;
        inner.active = active;
        inner.tun_status = status;
        inner.tun_error = None;
        inner.transition_id = None;
        inner.tun_interface = tun_interface;
        if active != TrafficCapture::Tun {
            inner.active_tun_dot = None;
        }
        // A successful TUN transition outside the dev `sudo` runner means the
        // elevated core wrote to the helper log (macOS) or the ProgramData
        // run-dir log (Windows scheduled task). Latch so the log view keeps
        // merging that file after TUN stops.
        if active == TrafficCapture::Tun && !ice_tun_sys::dev_sudo_runner_enabled() {
            inner.helper_core_used = true;
        }
        Ok(())
    }

    /// Fail a transition: no backend claimed, status + error recorded.
    pub(crate) fn fail_transition(
        &self,
        status: TunStatus,
        err: &AppError,
    ) -> Result<(), AppError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| lock_poisoned("capture state"))?;
        inner.active = TrafficCapture::Inactive;
        inner.tun_status = status;
        inner.tun_error = Some(err.clone());
        inner.transition_id = None;
        inner.tun_interface = None;
        inner.active_tun_dot = None;
        Ok(())
    }

    /// Side-effect-free preflight before switching from SystemProxy -> TUN so
    /// obvious precondition failures do not drop the active system proxy first.
    pub(crate) fn preflight_enable_tun(
        &self,
        settings: &AppSettings,
        core: &dyn CoreHandle,
    ) -> Result<(), AppError> {
        let backend = self
            .backend
            .lock()
            .map_err(|_| lock_poisoned("capture backend"))?;
        let capability = backend.capability();
        if !capability.supported {
            return Err(AppError::new(
                ErrorCode::TunNotSupported,
                capability
                    .reason
                    .unwrap_or_else(|| "TUN unavailable on this platform".to_string()),
            ));
        }
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            if inner.tun_status == TunStatus::RecoveryRequired {
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN cleanup is unverified; run recovery before enabling capture",
                ));
            }
        }
        match self.journal_has_outstanding_records() {
            Ok(true) => {
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN journal is not clean; run recovery before enabling capture",
                ));
            }
            Ok(false) => {}
            Err(err) => {
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN journal cannot be read; recovery is required ({})",
                        err.message
                    ),
                ));
            }
        }
        if crate::helper_install::helper_stale(self.resource_dir.as_deref())
            && !ice_tun_sys::dev_sudo_runner_enabled()
        {
            return Err(AppError::new(
                ErrorCode::TunHelperStale,
                "the installed helper does not match this app: update the helper in Settings first",
            ));
        }
        if crate::helper_install::elevation_in_flight() {
            return Err(AppError::new(
                ErrorCode::TunApplyFailed,
                "a privileged elevation operation is currently in progress",
            ));
        }
        if core.state().status != CoreStatus::Running {
            return Err(AppError::new(
                ErrorCode::CoreInvalidState,
                "core is not running; cannot enable TUN capture",
            ));
        }
        let platform = host_platform();
        let needs_resolvers =
            settings.tun.dns_hijack || platform.is_windows() || platform.is_linux();
        let selected = if needs_resolvers {
            Some(crate::dot_probe::dot_resolvers_for_tun()?)
        } else {
            None
        };
        let mut tun_config = tun_config_from_settings(settings);
        if settings.tun.dns_hijack {
            if let Some(selected) = selected {
                tun_config.hijack_dns_servers = selected.addresses();
            }
        }
        backend.prepare(&tun_config).map_err(map_tun)?;
        Ok(())
    }

    /// Enable TUN capture (`docs/tun.md`). Preconditions (checked here): platform
    /// gate green, no active system proxy, no in-flight transition, not in
    /// `RecoveryRequired`. The core must already be Running on the Diagnostic
    /// config (the Home start path ensures it); this stops the app-managed
    /// core and the backend's coordinator starts the elevated one, which the
    /// shell then adopts. Returns the resolved interface name (the caller
    /// commits it to `settings.json` only after the transition is healthy).
    pub fn enable_tun(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        binary: PathBuf,
    ) -> Result<Option<String>, AppError> {
        let mut backend = self
            .backend
            .lock()
            .map_err(|_| lock_poisoned("capture backend"))?;
        let capability = backend.capability();
        if !capability.supported {
            return Err(AppError::new(
                ErrorCode::TunNotSupported,
                capability
                    .reason
                    .unwrap_or_else(|| "TUN unavailable on this platform".to_string())
                    .to_string(),
            ));
        }
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            if inner.tun_status == TunStatus::RecoveryRequired {
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN cleanup is unverified; run recovery before enabling capture",
                ));
            }
            match inner.active {
                TrafficCapture::SystemProxy => {
                    return Err(AppError::new(
                        ErrorCode::TunApplyFailed,
                        "system proxy is active; disable it before enabling TUN",
                    ));
                }
                TrafficCapture::Tun if inner.tun_status == TunStatus::Enabled => {
                    // Already enabled: the resolved name is unchanged.
                    return Ok(None);
                }
                TrafficCapture::Tun => {
                    return Err(AppError::new(
                        ErrorCode::TunApplyFailed,
                        "TUN capture transition already in flight",
                    ));
                }
                TrafficCapture::Inactive => {}
            }
        }
        // Fail-closed journal guard: every non-clean journal is an outstanding
        // transition, even when granular ownership fields are empty. A
        // post-mutation journal write may have failed before the first record
        // became durable, so field-based inference could overwrite the only
        // evidence of an owned adapter or route.
        match self.journal_has_outstanding_records() {
            Ok(true) => {
                let app_err = AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN journal is not clean; run recovery before enabling capture",
                );
                let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
                return Err(app_err);
            }
            Ok(false) => {}
            Err(err) => {
                let app_err = AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN journal cannot be read; recovery is required ({})",
                        err.message
                    ),
                );
                let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
                return Err(app_err);
            }
        }

        // The installed helper must match this app before TUN uses it. A core
        // or helper binary that differs is refreshed by the elevated installer;
        // the previous copy must not be the one that captures traffic.
        if crate::helper_install::helper_stale(self.resource_dir.as_deref())
            && !ice_tun_sys::dev_sudo_runner_enabled()
        {
            let app_err = AppError::new(
                ErrorCode::TunHelperStale,
                "the installed helper does not match this app: update the helper in Settings first",
            );
            let _ = self.fail_transition(TunStatus::Error, &app_err);
            return Err(app_err);
        }

        // Publish `Preparing` *before* reading `elevation_in_flight()` so
        // concurrent elevation (`begin_elevation()` then `refuse_while_tun_active`)
        // cannot slip past both guards (Dekker mutual exclusion).
        let transition_id = Uuid::new_v4().to_string();
        self.begin_transition(TunStatus::Preparing, transition_id)?;
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);

        if crate::helper_install::elevation_in_flight() {
            let app_err = AppError::new(
                ErrorCode::TunApplyFailed,
                "a privileged elevation operation is currently in progress",
            );
            let _ = self.fail_transition(TunStatus::Error, &app_err);
            return Err(app_err);
        }

        // Reclaim a leftover root-owned core before a new capture (idempotent); it
        // would otherwise hold the inbound / Clash API ports and fail the start.
        // Runs after the active-backend checks, so a live TUN is never stopped.
        if let Err(err) = backend.stop_elevated_core().map_err(map_tun) {
            let _ = self.fail_transition(TunStatus::Error, &err);
            return Err(err);
        }

        let result = self.enable_tun_inner(settings, core, binary.clone(), &mut **backend);
        match result {
            Ok((interface, selected_dot)) => {
                self.finish_transition(TrafficCapture::Tun, TunStatus::Enabled, interface.clone())?;
                if let Ok(mut inner) = self.inner.lock() {
                    inner.active_tun_dot = selected_dot;
                }
                Ok(interface)
            }
            Err(err) => {
                let outstanding = self.journal_has_outstanding_records().unwrap_or(true);
                // Fail closed: no backend claimed. Only restart the app-managed
                // Diagnostic core when no TUN mutation is outstanding — otherwise
                // an elevated core / TUN routes may still be alive and restarting
                // Diagnostic would race its ports or obscure RecoveryRequired.
                if !outstanding && core.state().status == CoreStatus::Stopped {
                    let _ = self.rewrite_config(settings, CaptureIntent::Diagnostic);
                    match super::port_release::release_for_restart(settings, &binary, || {
                        backend.stop_elevated_core().map_err(map_tun)
                    }) {
                        Ok(()) => {
                            let core_paths =
                                build_core_paths_best_effort(&self.paths, settings, binary);
                            let _ = core.start(&core_paths);
                        }
                        Err(release_err) => {
                            tracing::warn!(
                                error = %release_err.message,
                                "enable_tun: diagnostic core not started; listen port still blocked"
                            );
                        }
                    }
                }
                // Check journal ownership before PermissionRequired so an
                // error after a partial mutation always fails closed.
                let status = if outstanding {
                    TunStatus::RecoveryRequired
                } else if err.is_code(ErrorCode::TunPermissionRequired) {
                    TunStatus::PermissionRequired
                } else {
                    TunStatus::Error
                };
                let _ = self.fail_transition(status, &err);
                Err(err)
            }
        }
    }

    /// The actual transition; `self` holds the backend lock. Returns the
    /// applied interface name on success. Leaves the journal coherent on
    /// every failure (clean when nothing was mutated, error otherwise — the
    /// startup recovery driver converges the rest).
    pub(crate) fn enable_tun_inner(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        binary: PathBuf,
        backend: &mut dyn TunBackend,
    ) -> Result<(Option<String>, Option<ice_config::SelectedDot>), AppError> {
        let journal = TunJournal::new(
            self.inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?
                .transition_id
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            self.owner.clone(),
        );
        journal.save(&self.paths.tun_state()).map_err(map_tun)?;

        // Choose resolvers before the elevated core installs routes, so the
        // probe uses the physical default route. A total miss stops here,
        // before any system DNS change.
        let platform = host_platform();
        let needs_resolvers =
            settings.tun.dns_hijack || platform.is_windows() || platform.is_linux();
        let selected = if needs_resolvers {
            match crate::dot_probe::dot_resolvers_for_tun() {
                Ok(selected) => Some(selected),
                Err(err) => {
                    self.journal_clean("DNS resolver probe failed; nothing was mutated")?;
                    return Err(err);
                }
            }
        } else {
            None
        };
        let mut tun_config = tun_config_from_settings(settings);
        if settings.tun.dns_hijack {
            if let Some(selected) = selected {
                tun_config.hijack_dns_servers = selected.addresses();
            }
        }

        // prepare — side-effect free; resolves the interface name.
        let prepared = match backend.prepare(&tun_config) {
            Ok(prepared) => prepared,
            Err(err) => {
                self.journal_clean("prepare rejected the tun config")?;
                return Err(map_tun(err));
            }
        };

        if core.state().status != CoreStatus::Running {
            self.journal_clean("core not running; nothing was mutated")?;
            return Err(AppError::new(
                ErrorCode::CoreInvalidState,
                "core is not running; cannot enable TUN capture",
            ));
        }

        // Build the Tun config with the resolved interface name.
        let resolved_name = prepared.config.interface_name.clone();
        let mut tun_settings = settings.clone();
        if let Some(name) = &resolved_name {
            tun_settings.tun.interface_name = Some(name.clone());
        }
        let rewritten = self.rewrite_config_with_dot(&tun_settings, CaptureIntent::Tun, selected);
        if let Err(err) = rewritten {
            self.journal_clean("tun config generation failed; nothing was mutated")?;
            return Err(err);
        }

        // Release the app-managed (non-elevated) core; the elevated core
        // takes over. On any later failure the app core is restarted on the
        // Diagnostic config by the caller's error path.
        if let Err(err) = core.stop(&self.paths.pid()) {
            self.journal_clean("core stop failed; nothing was mutated")?;
            return Err(AppError::from(err));
        }

        // Bind before the elevated core starts. This install's leftover
        // sing-box is stopped; another program is reported by name and pid;
        // only a port with no listener is retried. A failed probe does not
        // apply TUN.
        if let Err(err) = super::port_release::release_for_restart(&tun_settings, &binary, || {
            backend.stop_elevated_core().map_err(map_tun)
        }) {
            self.journal_clean("listen ports still blocked; elevated core was not started")?;
            return Err(err);
        }

        // The backend starts the elevated core with config.json (coordinator)
        // and journals the observed ownership.
        let applied = match backend.apply(&prepared) {
            Ok(applied) => applied,
            Err(err) => {
                let journal_unchanged = TunJournal::load(&self.paths.tun_state())
                    .ok()
                    .flatten()
                    .is_some_and(|j| {
                        j.state == JournalState::Preparing
                            && j.last_completed_step == steps::JOURNAL_PREPARING
                            && j.interface_name.is_none()
                            && j.addresses.is_empty()
                            && j.routes.is_empty()
                            && j.dns_before.is_none()
                            && j.dns_after.is_none()
                    });
                if err.code == ErrorCode::TunPermissionRequired && journal_unchanged {
                    self.journal_clean("permission required before any mutation")?;
                } else {
                    self.journal_error("apply failed; startup recovery verifies cleanup")?;
                }
                return Err(map_tun(err));
            }
        };

        // Every post-apply step runs through one fail-closed teardown path so
        // an error in path resolution, core adopt/start, verify, or journal
        // recording never leaks a running elevated core or live TUN routes.
        let post_apply: Result<(), AppError> = (|| {
            let core_paths = build_core_paths(&self.paths, &tun_settings, binary)?;
            if let Some(pid) = applied.core_pid {
                core.adopt_external(pid, &core_paths)
                    .map_err(AppError::from)?;
            } else {
                core.start(&core_paths).map_err(AppError::from)?;
            }

            let health = backend.verify(&applied).map_err(map_tun)?;
            if !health.all_ok() {
                tracing::error!(
                    ?health,
                    interface = %applied.interface_name.as_deref().unwrap_or("none"),
                    expected_addresses = ?applied.expected_addresses,
                    expected_routes = ?applied.expected_routes,
                    dns_before_snapshot_len = applied
                        .dns_before
                        .as_ref()
                        .map(|snapshot| snapshot.platform_snapshot.len()),
                    dns_after_snapshot_len = applied
                        .dns_after
                        .as_ref()
                        .map(|snapshot| snapshot.platform_snapshot.len()),
                    "tun readiness checks disagreed"
                );
                return Err(AppError::new(
                    ErrorCode::TunHealthcheckFailed,
                    "TUN readiness check failed; capture released",
                ));
            }

            let mut journal = TunJournal::load(&self.paths.tun_state())
                .map_err(map_tun)?
                .unwrap_or(journal);
            journal
                .record(
                    &self.paths.tun_state(),
                    JournalState::Applied,
                    steps::VERIFY_APPLIED,
                    |_| {},
                )
                .map_err(map_tun)?;
            Ok(())
        })();

        if let Err(err) = post_apply {
            return Err(self.teardown_after_apply_failure(err, &applied, core, backend));
        }

        // The resolved interface name is NOT persisted here: the caller
        // commits `settings.json` only after the transition is healthy
        // (`docs/tun.md` commit-after-health), so a later commit failure cannot
        // leave a half-committed settings file.
        Ok((resolved_name, selected))
    }

    /// Release fail-closed after `backend.apply` succeeded but a subsequent
    /// step (adopt/start, verify, or journal commit) failed. Stops the elevated
    /// core and restores OS state via `backend.restore` BEFORE `core.stop`.
    fn teardown_after_apply_failure(
        &self,
        err: AppError,
        applied: &AppliedTun,
        core: &mut dyn CoreHandle,
        backend: &mut dyn TunBackend,
    ) -> AppError {
        let restore_result = backend.restore(applied);
        let stop_result = core.stop(&self.paths.pid());
        match (restore_result, stop_result) {
            (Ok(()), Ok(())) => {
                match self.journal_clean("enable failed after apply; release verified") {
                    Ok(()) => err,
                    Err(journal_err) => {
                        self.journal_recovery_required(None);
                        AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!(
                            "TUN enable failed ({err}) and journal cleanup could not be recorded ({journal_err}); fail-closed"
                        ),
                    )
                    }
                }
            }
            (Err(release_err), _) => {
                self.journal_recovery_required(None);
                let release_app_err = map_tun(release_err);
                AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN enable failed ({err}) and cleanup is unconfirmed ({}); fail-closed",
                        release_app_err.message
                    ),
                )
            }
            (Ok(()), Err(stop_err)) => {
                self.journal_recovery_required(None);
                let stop_app_err = AppError::from(stop_err);
                AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN enable failed ({err}) and core stop is unconfirmed ({}); fail-closed",
                        stop_app_err.message
                    ),
                )
            }
        }
    }

    /// Disable whichever backend is active (`docs/tun.md`): restores the OS proxy
    /// for the system-proxy backend, or releases TUN capture and — when
    /// `restart_diagnostic` — brings the app-managed core back on the
    /// Mixed-only config. Idempotent when nothing is active.
    pub fn disable_active_backend(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        proxy: &dyn SystemProxy,
        binary: PathBuf,
        restart_diagnostic: bool,
    ) -> Result<(), AppError> {
        let mut backend = self
            .backend
            .lock()
            .map_err(|_| lock_poisoned("capture backend"))?;
        match self.active_backend() {
            TrafficCapture::Inactive => Ok(()),
            TrafficCapture::SystemProxy => {
                orchestrate_disable_system_proxy(&self.paths, proxy)?;
                self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None)
            }
            TrafficCapture::Tun => {
                self.disable_tun(settings, core, binary, restart_diagnostic, &mut **backend)
            }
        }
    }

    pub(crate) fn disable_tun(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        binary: PathBuf,
        restart_diagnostic: bool,
        backend: &mut dyn TunBackend,
    ) -> Result<(), AppError> {
        self.begin_transition(TunStatus::Stopping, Uuid::new_v4().to_string())?;
        let result = self.disable_tun_inner(settings, core, binary, restart_diagnostic, backend);
        if let Err(err) = &result {
            if self.tun_status() == TunStatus::Stopping {
                let _ = self.fail_transition(TunStatus::RecoveryRequired, err);
            }
        }
        result
    }

    fn disable_tun_inner(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        binary: PathBuf,
        restart_diagnostic: bool,
        backend: &mut dyn TunBackend,
    ) -> Result<(), AppError> {
        let mut journal = match TunJournal::load(&self.paths.tun_state()) {
            Ok(Some(journal)) => journal,
            Ok(None) => {
                let _ = backend.stop_elevated_core();
                let _ = core.stop(&self.paths.pid());
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "tun journal missing while TUN capture is active; fail-closed",
                ));
            }
            Err(err) => {
                let _ = backend.stop_elevated_core();
                let _ = core.stop(&self.paths.pid());
                let app_err = map_tun(err);
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "tun journal unreadable while TUN capture is active; fail-closed ({})",
                        app_err.message
                    ),
                ));
            }
        };
        let applied = AppliedTun::from_journal(&journal);
        // Best-effort journal transition: a full disk must not prevent tearing
        // down the active elevated core and restoring OS DNS/routes.
        if let Err(err) = journal.record(
            &self.paths.tun_state(),
            JournalState::Restoring,
            steps::RESTORE_STARTED,
            |_| {},
        ) {
            tracing::warn!(error = %err, "disable_tun: failed to record Restoring state; continuing teardown");
        }

        // Release capture: the backend restore first — on the native path it
        // stops the elevated core through the coordinator (the only component
        // that may signal a root-owned process) and verifies teardown — then
        // stop the app-managed core. Both must succeed before the journal is
        // marked clean; an unverified release is fail-closed.
        tracing::info!(iface = ?applied.interface_name, "disable_tun: restore start");
        let restore_result = backend.restore(&applied);
        tracing::info!(result = ?restore_result.as_ref().map(|_| "ok").map_err(|e| e.message.as_str()), "disable_tun: restore done");
        let stop_result = core.stop(&self.paths.pid());
        tracing::info!(result = ?stop_result.as_ref().map(|_| "ok").map_err(|e| e.to_string()), "disable_tun: core stop done");
        match (restore_result, stop_result) {
            (Ok(()), Ok(())) => {
                crate::dot_probe::invalidate_cache();
            }
            (Err(err), _) => {
                self.journal_recovery_required(Some(journal));
                let app_err = map_tun(err);
                let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!("TUN cleanup unconfirmed; fail-closed ({})", app_err.message),
                ));
            }
            (Ok(()), Err(stop_err)) => {
                self.journal_recovery_required(Some(journal));
                let app_err = AppError::from(stop_err);
                let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "TUN resources released but core stop unconfirmed; fail-closed ({})",
                        app_err.message
                    ),
                ));
            }
        }

        // Journal clean; capture is disabled. `settings.json` is untouched.
        let mut journal = TunJournal::load(&self.paths.tun_state())
            .ok()
            .flatten()
            .unwrap_or(journal);
        if let Err(err) = journal.record(
            &self.paths.tun_state(),
            JournalState::Clean,
            steps::VERIFY_CLEAN,
            |j| {
                j.interface_name = None;
                j.interface_id = None;
                j.addresses.clear();
                j.routes.clear();
                j.expected_addresses.clear();
                j.expected_routes.clear();
                j.dns_before = None;
                j.dns_after = None;
            },
        ) {
            let app_err = AppError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "TUN resources released but clean journal could not be recorded; fail-closed ({})",
                    err.message
                ),
            );
            let _ = self.fail_transition(TunStatus::RecoveryRequired, &app_err);
            return Err(app_err);
        }
        self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None)?;

        if restart_diagnostic {
            tracing::info!("disable_tun: regenerating diagnostic config and restarting core");
            self.rewrite_config(settings, CaptureIntent::Diagnostic)?;
            // Bind first. This install's leftover sing-box is stopped; another
            // program is reported by name and pid; only a port with no listener
            // is retried. A failed probe does not start the core.
            super::port_release::release_for_restart(settings, &binary, || {
                backend.stop_elevated_core().map_err(map_tun)
            })?;
            let core_paths = build_core_paths(&self.paths, settings, binary)?;
            core.start(&core_paths).map_err(AppError::from)?;
        }
        Ok(())
    }
}
