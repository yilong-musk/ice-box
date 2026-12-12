// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl CaptureController {
    /// Watchdog path: sing-box exited unexpectedly while TUN was claimed.
    /// Runs the idempotent release + verification and writes the Diagnostic
    /// config so a later automatic core start cannot recreate TUN. Returns a
    /// UI warning when cleanup cannot be confirmed (fail-closed).
    pub fn handle_unexpected_core_exit(
        &self,
        core: &mut dyn CoreHandle,
        settings: &AppSettings,
    ) -> Option<UiMessage> {
        if self.active_backend() != TrafficCapture::Tun {
            return None;
        }
        let mut backend = match self.backend.lock() {
            Ok(backend) => backend,
            Err(_) => return Some(UiMessage::new("recover.controllerUnavailable")),
        };
        let _ = self.begin_transition(TunStatus::Stopping, Uuid::new_v4().to_string());
        let mut journal = match TunJournal::load(&self.paths.tun_state()) {
            Ok(Some(journal)) => journal,
            _ => {
                // TUN was claimed but the journal is missing or unreadable:
                // ownership cannot be verified, so fail closed to
                // RecoveryRequired — a plain Error would allow a new
                // activation to overwrite unknown state.
                let _ = self.fail_transition(
                    TunStatus::RecoveryRequired,
                    &AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        "journal missing while TUN capture was active",
                    ),
                );
                return Some(UiMessage::new("recover.tunJournalMissing"));
            }
        };
        let applied = AppliedTun::from_journal(&journal);
        journal
            .record(
                &self.paths.tun_state(),
                JournalState::Restoring,
                steps::RESTORE_STARTED,
                |_| {},
            )
            .ok();
        match backend.restore(&applied) {
            Ok(()) => {
                let mut journal = TunJournal::load(&self.paths.tun_state())
                    .ok()
                    .flatten()
                    .unwrap_or(journal);
                journal
                    .record(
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
                    )
                    .ok();
                // The Diagnostic config prevents auto-start from recreating TUN.
                crate::dot_probe::invalidate_cache();
                let _ = self.rewrite_config(settings, CaptureIntent::Diagnostic);
                let _ = self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None);
                tracing::info!("tun capture released after unexpected sing-box exit");
                None
            }
            Err(err) => {
                tracing::error!(error = %err, "tun cleanup after unexpected core exit failed");
                let mut journal = TunJournal::load(&self.paths.tun_state())
                    .ok()
                    .flatten()
                    .unwrap_or(journal);
                journal
                    .record(
                        &self.paths.tun_state(),
                        JournalState::RecoveryRequired,
                        steps::RESTORE_STARTED,
                        |_| {},
                    )
                    .ok();
                let _ = core.stop(&self.paths.pid());
                let _ = self.fail_transition(
                    TunStatus::RecoveryRequired,
                    &AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!("TUN cleanup unconfirmed ({err})"),
                    ),
                );
                Some(
                    UiMessage::new("recover.tunCleanupUnconfirmed").with("detail", err.to_string()),
                )
            }
        }
    }

    /// Reclaim a leftover root-owned core from a previous session. The
    /// unprivileged process cannot signal a helper-started core, so stop it
    /// through the elevated coordinator unconditionally (idempotent: a healthy
    /// session with no leftover core is a no-op) — this guarantees a later
    /// start / re-enable never hits `bind: address already in use` even when
    /// the pid file was cleared. Must only run while no TUN capture is active
    /// (startup, before any capture claims the backend).
    pub fn reclaim_orphan_elevated_core(&self, core: &mut dyn CoreHandle) -> Result<(), AppError> {
        {
            let mut backend = self
                .backend
                .lock()
                .map_err(|_| lock_poisoned("capture backend"))?;
            // The coordinator's Stop is idempotent and helper-side reclaims a
            // leftover core recorded in the pid file even after a helper
            // restart; a non-orphan / absent core is left untouched there.
            backend.stop_elevated_core().map_err(map_tun)?;
        }
        // Converge the app-side state and clear any stale pid file.
        let cores = crate::orchestrate::orphan_reclaim_cores();
        let core_refs: Vec<&Path> = cores.iter().map(Path::new).collect();
        core.reclaim_orphan_pid(&self.paths.pid(), &core_refs)
            .map_err(AppError::from)
    }

    /// Self-heal after wake / network change: while TUN capture is active, if
    /// the interface and routes are intact but the platform DNS drifted from
    /// the journaled snapshot (the classic "TUN is on but nothing resolves"
    /// after sleep), re-apply the DNS snapshot through the elevated
    /// coordinator. Returns a UI warning when a repair fails.
    pub fn heal_tun_dns(&self) -> Option<UiMessage> {
        if self.active_backend() != TrafficCapture::Tun {
            return None;
        }
        let journal = match TunJournal::load(&self.paths.tun_state()) {
            Ok(Some(journal)) => journal,
            _ => return None,
        };
        let applied = AppliedTun::from_journal(&journal);
        let mut backend = match self.backend.lock() {
            Ok(backend) => backend,
            Err(_) => return Some(UiMessage::new("recover.controllerUnavailable")),
        };
        let health = match backend.verify(&applied) {
            Ok(health) => health,
            Err(_) => return None, // verify errors are owned by the core-exit watchdog
        };
        if !health.interface_up || !health.addresses_present || !health.routes_owned {
            return None; // the TUN itself is gone; the unexpected-exit watchdog owns it
        }
        if health.dns_consistent {
            return None;
        }
        match backend.reapply_dns_if_stale(&applied) {
            Ok(true) => {
                tracing::info!("TUN DNS re-applied after wake / network change");
                None
            }
            Ok(false) => None,
            Err(err) => {
                tracing::error!(error = %err, "TUN DNS re-apply failed");
                Some(UiMessage::new("recover.tunDnsFailed").with("detail", err.message.clone()))
            }
        }
    }

    fn mark_tun_recovery_required(&self, err: &AppError) -> Result<(), AppError> {
        if self.active_backend() == TrafficCapture::SystemProxy
            || proxy_backup_indicates_ownership(&self.paths.proxy_backup())
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            inner.active = TrafficCapture::SystemProxy;
            inner.tun_status = TunStatus::RecoveryRequired;
            inner.tun_error = Some(err.clone());
            inner.transition_id = None;
            Ok(())
        } else {
            self.fail_transition(TunStatus::RecoveryRequired, err)
        }
    }

    fn ensure_diagnostic_core_running(
        &self,
        settings: &AppSettings,
        core: &mut dyn CoreHandle,
        binary: PathBuf,
    ) -> Result<(), AppError> {
        let changed = self.rewrite_config(settings, CaptureIntent::Diagnostic)?;
        if core.state().status != CoreStatus::Running || changed {
            if core.state().status == CoreStatus::Running {
                let _ = core.stop(&self.paths.pid());
            }
            let mut backend = self
                .backend
                .lock()
                .map_err(|_| lock_poisoned("capture backend"))?;
            super::port_release::release_for_restart(settings, &binary, || {
                backend.stop_elevated_core().map_err(map_tun)
            })?;
            drop(backend);
            let core_paths = build_core_paths(&self.paths, settings, binary)?;
            core.start(&core_paths).map_err(AppError::from)?;
        }
        Ok(())
    }

    /// Recovery (inside the orchestration lock, `docs/tun.md`): discard an
    /// interrupted settings transaction, then run the journal recovery
    /// driver. Never enables capture. Returns a UI warning when anything
    /// needs attention. Used by startup (after orphan-core reclamation)
    /// and by the on-demand "Retry recovery" action from the UI.
    pub fn recover(&self, core: &mut dyn CoreHandle) -> Result<Vec<UiMessage>, AppError> {
        let mut warnings: Vec<UiMessage> = Vec::new();

        if self.paths.pending_settings().is_file() {
            tracing::warn!(
                "interrupted settings transaction; committed settings are the old state"
            );
            let _ = fs::remove_file(self.paths.pending_settings());
            warnings.push(UiMessage::new("recover.pendingSettings"));
        }

        let mut backend = self
            .backend
            .lock()
            .map_err(|_| lock_poisoned("capture backend"))?;
        let outcome = {
            let journal_path = &self.paths.tun_state();
            let mut driver = RecoveryDriver::new(journal_path, &mut **backend, &self.owner);
            match driver.recover() {
                Ok(outcome) => outcome,
                Err(err) => {
                    let app_err = map_tun(err);
                    let recovery_err = AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!("TUN recovery could not be verified ({})", app_err.message),
                    );
                    let _ = self.mark_tun_recovery_required(&recovery_err);
                    return Err(recovery_err);
                }
            }
        };
        match outcome {
            RecoveryOutcome::NothingToDo | RecoveryOutcome::Cleaned => {
                // Recovery never enables capture; after a verified clean (or
                // with nothing outstanding) the controller starts from the
                // disabled baseline. When a journal was cleaned, rewrite the
                // Diagnostic config so a later automatic core start can never
                // recreate TUN from a stale runtime file.
                if outcome == RecoveryOutcome::Cleaned {
                    if self.active_backend() == TrafficCapture::Tun
                        || core.state().status == CoreStatus::Error
                    {
                        let _ = core.stop(&self.paths.pid());
                    }
                    let settings =
                        crate::orchestrate::current_settings(&self.paths).unwrap_or_default();
                    let _ = self.rewrite_config(&settings, CaptureIntent::Diagnostic);
                }
                // The system proxy may still be applied, and reporting Inactive
                // while it is owned would let a later TUN enable double-capture.
                // Clear any stale TUN recovery state while keeping SystemProxy.
                if self.active_backend() == TrafficCapture::SystemProxy
                    || proxy_backup_indicates_ownership(&self.paths.proxy_backup())
                {
                    tracing::info!(
                        "recovery finished while the system proxy is still applied; keeping it as the active capture backend"
                    );
                    let _ = self.set_system_proxy_active();
                } else {
                    let _ =
                        self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None);
                }
            }
            RecoveryOutcome::ForeignJournal => {
                let err = AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN journal belongs to another installation; manual cleanup is required before enabling capture",
                );
                let _ = self.mark_tun_recovery_required(&err);
                warnings.push(UiMessage::new("recover.tunCleanupRetry"));
            }
            RecoveryOutcome::RecoveryRequired => {
                let err = AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN cleanup unconfirmed; new TUN activation is blocked",
                );
                let _ = self.mark_tun_recovery_required(&err);
                warnings.push(UiMessage::new("recover.tunCleanupRetry"));
            }
        }
        Ok(warnings)
    }

    /// Serialized live backend switch for a `tun.enabled` flip while capture is
    /// active, or a TUN topology change that keeps it enabled (`docs/tun.md`).
    /// Writes the pending record first and commits `settings.json` only after
    /// the new backend is healthy; on failure it rolls back, and an uncertain
    /// rollback leaves both backends disabled in `RecoveryRequired`. Returns
    /// `Ok(true)` when a backend transition ran, or `Ok(false)` when the active
    /// backend already matched the candidate and only settings were persisted.
    pub fn transition_tun_settings(
        &self,
        previous: &AppSettings,
        candidate: &AppSettings,
        core: &mut dyn CoreHandle,
        proxy: &dyn SystemProxy,
        binary: PathBuf,
    ) -> Result<bool, AppError> {
        // Pre-reconcile the candidate against the active profile so
        // `generate_config` never persists settings mid-transition.
        let candidate = self.reconciled_candidate(candidate);
        let pending = PendingSettingsRecord {
            candidate: candidate.clone(),
            created_at: crate::now_rfc3339(),
        };
        write_json_atomic(&self.paths.pending_settings(), &pending).map_err(AppError::from)?;

        let active = self.active_backend();
        // When the active backend already matches the candidate (e.g. a rollback
        // landed there), just persist: erroring would surface a bogus save failure.
        let transition_needed = match (active, previous.tun.enabled, candidate.tun.enabled) {
            (TrafficCapture::SystemProxy, false, true) | (TrafficCapture::Tun, true, false) => true,
            (TrafficCapture::Tun, true, true) => {
                tun_topology_changed(&previous.tun, &candidate.tun)
            }
            _ => false,
        };
        if !transition_needed {
            save_settings_for(&self.paths.settings(), &candidate, host_platform())?;
            let _ = fs::remove_file(self.paths.pending_settings());
            return Ok(false);
        }

        if active == TrafficCapture::SystemProxy && !previous.tun.enabled && candidate.tun.enabled {
            if let Err(err) = self.preflight_enable_tun(&candidate, core) {
                let _ = fs::remove_file(self.paths.pending_settings());
                return Err(err);
            }
        }

        // Run the transition inside a closure so every intermediate `?`
        // feeds the rollback + pending cleanup below instead of returning
        // early and leaving a stale pending record or an uncommitted switch.
        // The closure returns the resolved TUN interface name (when TUN ended
        // up enabled) so the final commit can fold it into `settings.json`.
        let transition: Result<Option<String>, AppError> = (|| {
            match (active, previous.tun.enabled, candidate.tun.enabled) {
                // system proxy -> tun
                (TrafficCapture::SystemProxy, false, true) => {
                    orchestrate_disable_system_proxy(&self.paths, proxy)?;
                    let _ =
                        self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None);
                    self.enable_tun(&candidate, core, binary.clone())
                }
                // tun -> system proxy
                (TrafficCapture::Tun, true, false) => {
                    // Restart Diagnostic directly on `candidate` so the core
                    // listens on the exact endpoints `enable_system_proxy` sets.
                    self.disable_active_backend(&candidate, core, proxy, binary.clone(), true)?;
                    self.enable_system_proxy(&candidate, core, proxy)?;
                    Ok(None)
                }
                // TUN topology change while TUN stays enabled: explicit
                // stop/reconfigure/start (`docs/tun.md`, no in-place mutation).
                (TrafficCapture::Tun, true, true) => {
                    self.disable_active_backend(previous, core, proxy, binary.clone(), true)?;
                    self.enable_tun(&candidate, core, binary.clone())
                }
                _ => unreachable!("transition_needed was checked above"),
            }
        })();

        match transition {
            Ok(resolved_name) => {
                // The requested backend is healthy and active. Commit the
                // candidate — folding in the resolved TUN interface name —
                // and only then clear the pending record.
                let mut committed = candidate.clone();
                if let Some(name) = &resolved_name {
                    committed.tun.interface_name = Some(name.clone());
                }
                match save_settings_for(&self.paths.settings(), &committed, host_platform()) {
                    Ok(()) => {
                        let _ = fs::remove_file(self.paths.pending_settings());
                        Ok(true)
                    }
                    Err(commit_err) => {
                        // settings.json could not be committed: roll the
                        // backend back to the previous state and KEEP the
                        // pending record so startup recovery does not treat
                        // the committed (old) settings as the running truth.
                        let rollback = self
                            .rollback_after_commit_failure(previous, active, core, proxy, binary);
                        match rollback {
                            Ok(()) => Err(commit_err),
                            Err(rollback_err) => {
                                let _ = self.fail_transition(
                                    TunStatus::RecoveryRequired,
                                    &AppError::new(
                                        ErrorCode::TunRecoveryRequired,
                                        format!(
                                            "settings commit failed ({commit_err}) and backend rollback is unconfirmed ({rollback_err})"
                                        ),
                                    ),
                                );
                                Err(AppError::new(
                                    ErrorCode::TunRecoveryRequired,
                                    "settings commit failed and backend rollback is unconfirmed; both backends are disabled. Retry recovery",
                                ))
                            }
                        }
                    }
                }
            }
            Err(err) => {
                let rollback = self.rollback_backend(previous, active, core, proxy, binary);
                let _ = fs::remove_file(self.paths.pending_settings());
                match rollback {
                    Ok(()) => Err(err),
                    Err(rollback_err) => {
                        let _ = self.fail_transition(
                            TunStatus::RecoveryRequired,
                            &AppError::new(
                                ErrorCode::TunRecoveryRequired,
                                format!("switch failed ({err}) and rollback is unconfirmed ({rollback_err})"),
                            ),
                        );
                        Err(AppError::new(
                            ErrorCode::TunRecoveryRequired,
                            "backend switch failed and rollback is unconfirmed; both backends are disabled. Retry recovery",
                        ))
                    }
                }
            }
        }
    }

    /// Roll back a transition whose *commit* failed: the new backend is
    /// healthy and active, so it is disabled first (release TUN / restore
    /// the OS proxy), then the backend that was active before the transition
    /// is restored.
    pub(crate) fn rollback_after_commit_failure(
        &self,
        previous: &AppSettings,
        previous_active: TrafficCapture,
        core: &mut dyn CoreHandle,
        proxy: &dyn SystemProxy,
        binary: PathBuf,
    ) -> Result<(), AppError> {
        match self.active_backend() {
            TrafficCapture::Tun => {
                self.disable_active_backend(previous, core, proxy, binary.clone(), true)?;
            }
            TrafficCapture::SystemProxy => {
                orchestrate_disable_system_proxy(&self.paths, proxy)?;
                let _ = self.finish_transition(TrafficCapture::Inactive, TunStatus::Disabled, None);
            }
            TrafficCapture::Inactive => {}
        }
        if previous.tun.enabled {
            self.ensure_diagnostic_core_running(previous, core, binary.clone())?;
            self.enable_tun(previous, core, binary).map(|_| ())
        } else if previous_active == TrafficCapture::SystemProxy {
            self.ensure_diagnostic_core_running(previous, core, binary)?;
            self.enable_system_proxy(previous, core, proxy)
        } else {
            Ok(())
        }
    }

    /// Reconcile a transition candidate's selected tag against the active
    /// profile, without writing disk (`docs/tun.md` commit-after-health).
    pub(crate) fn reconciled_candidate(&self, settings: &AppSettings) -> AppSettings {
        use ice_engine::{load_index, SubscriptionPaths};
        let sub_paths = SubscriptionPaths::from_app(&self.paths);
        match load_index(&sub_paths).ok().and_then(|index| {
            self.profile_cache
                .load_resident(&sub_paths, &index, host_platform())
                .ok()
        }) {
            Some(profile) => crate::orchestrate::reconcile_selected_tag(settings, &profile),
            None => settings.clone(),
        }
    }

    /// Policy-only apply while TUN capture is active (`docs/tun.md`). The app
    /// cannot signal the elevated core (a non-root SIGHUP fails with EPERM), so
    /// every change runs stop/reconfigure/start through the backend and
    /// re-verifies health; a restart that drops resources is a disable/re-apply,
    /// never a transparent reload. A failed rollback fail-closes to
    /// `RecoveryRequired`.
    pub fn apply_while_tun_active(
        &self,
        settings: &AppSettings,
        previous: &AppSettings,
        core: &mut dyn CoreHandle,
        proxy: &dyn SystemProxy,
        binary: PathBuf,
    ) -> Result<(), AppError> {
        if self.active_backend() != TrafficCapture::Tun {
            return Err(AppError::new(
                ErrorCode::CoreInvalidState,
                "apply requested while TUN capture is not active",
            ));
        }
        self.disable_active_backend(previous, core, proxy, binary.clone(), true)?;
        match self.enable_tun(settings, core, binary.clone()) {
            Ok(_resolved_name) => Ok(()),
            Err(err) => {
                // The failed candidate may have left a non-clean journal even
                // when no ownership fields became durable. Reconcile that
                // journal before attempting the old configuration; otherwise
                // the fail-closed activation guard would block the rollback.
                let rollback = match self.recover(core) {
                    Ok(_) if self.tun_status() != TunStatus::RecoveryRequired => self
                        .ensure_diagnostic_core_running(previous, core, binary.clone())
                        .and_then(|()| self.enable_tun(previous, core, binary)),
                    Ok(_) => Err(AppError::new(
                        ErrorCode::TunRecoveryRequired,
                        "TUN recovery remains unverified after apply failure",
                    )),
                    Err(recovery_err) => Err(recovery_err),
                };
                match rollback {
                    Ok(_) => Err(err),
                    Err(rollback_err) => {
                        let _ = self.fail_transition(
                            TunStatus::RecoveryRequired,
                            &AppError::new(
                                ErrorCode::TunRecoveryRequired,
                                format!("apply failed ({err}) and TUN rollback is unconfirmed ({rollback_err})"),
                            ),
                        );
                        Err(AppError::new(
                            ErrorCode::TunRecoveryRequired,
                            "TUN config apply failed and rollback is unconfirmed; fail-closed. Retry recovery",
                        ))
                    }
                }
            }
        }
    }

    /// Best-effort restore of the backend that was active before a failed
    /// transition. Uncertain outcomes surface as errors (the caller then
    /// enters `RecoveryRequired`).
    pub(crate) fn rollback_backend(
        &self,
        previous: &AppSettings,
        previous_active: TrafficCapture,
        core: &mut dyn CoreHandle,
        proxy: &dyn SystemProxy,
        binary: PathBuf,
    ) -> Result<(), AppError> {
        // A failed transition can leave a non-clean journal even when the
        // backend reports an error before ownership fields were persisted.
        // Recovery is the only safe way to establish a clean baseline before
        // restoring the previous backend.
        if self.journal_has_outstanding_records().unwrap_or(true) {
            self.recover(core)?;
            if self.tun_status() == TunStatus::RecoveryRequired {
                return Err(AppError::new(
                    ErrorCode::TunRecoveryRequired,
                    "TUN recovery remains unverified; previous backend is not restored",
                ));
            }
        }
        if previous.tun.enabled {
            self.ensure_diagnostic_core_running(previous, core, binary.clone())?;
            self.enable_tun(previous, core, binary).map(|_| ())
        } else if previous_active == TrafficCapture::SystemProxy {
            self.ensure_diagnostic_core_running(previous, core, binary)?;
            self.enable_system_proxy(previous, core, proxy)
        } else {
            Ok(())
        }
    }
}
