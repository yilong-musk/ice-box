// SPDX-License-Identifier: GPL-3.0-or-later

//! Process lifecycle and status state machine for the sing-box core.

mod binary;
mod clash_api;
mod clash_port;
mod error;
mod health;
mod listeners;
mod log_rotate;
mod pid;
mod process;
mod reload;
mod traffic;

pub use binary::{
    binary_in_target_root, current_target_dir, resolve_singbox_binary,
    resolve_singbox_binary_preferring_resource, BUNDLED_SINGBOX_VERSION,
};
pub use clash_api::{
    close_all_connections, close_connection, connections, get_mode, proxy_delay, proxy_group_heads,
    proxy_groups, proxy_selected_now, select_group, select_outbound, set_mode, traffic_sample,
    ConnectionInfo, ConnectionsSnapshot, GroupHead, GroupState, TrafficSample, DELAY_TEST_URL,
    SELECTOR_TAG,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use clash_api::{MockClashApi, RecordedRequest, MOCK_CONNECTIONS_BODY};
pub use clash_port::{pick_free_clash_api_port, relocate_clash_api_port};
pub use error::CoreError;
pub use health::{
    tcp_bind_available, tcp_port_is_in_use, wait_tcp_ready, wait_tcp_ready_until,
    FailingHealthProbe, HealthCancel, HealthEndpoints, HealthProbe, ImmediateHealthProbe,
    SequenceHealthProbe, TcpHealthProbe, HEALTHCHECK_POLL_INTERVAL, HEALTHCHECK_TIMEOUT,
    SPAWN_HEALTHCHECK_TIMEOUT,
};
pub use listeners::{stop_listen_owner, tcp_listen_owners, ListenOwner};
pub use log_rotate::{
    cap_log_file, log_file_oversized, trim_log_file, truncate_log_file, APP_LOG_KEEP,
    CORE_LOG_KEEP, CORE_LOG_MAX_BYTES, SIZED_LOG_MAX_BYTES, SIZED_LOG_TRIM_BYTES,
};
pub use pid::{clear_pid, parse_pid_contents, purge_invalid_pid_file, read_pid, write_pid};
pub use process::{
    pid_is_alive, stop_process, CommandSpawner, ManagedProcess, MockProcess, MockSpawner,
    PidProcess, ProcessSpawner, STOP_GRACE_TIMEOUT,
};
pub use reload::{
    ConfigReloader, MockReloadMode, MockReloader, SignalReloader, WINDOWS_PORT_RELEASE_WAIT,
};
pub use traffic::{
    TimedTrafficSample, TrafficDelta, TrafficMonitor, TrafficSnapshot, TRAFFIC_HISTORY_MAX,
    TRAFFIC_WINDOW_MS,
};

// CoreHandle is defined below with CoreController.

use ice_types::UiMessage;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// High-level runtime status exposed to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error,
}

/// Snapshot returned by status queries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoreState {
    pub status: CoreStatus,
    pub message: Option<UiMessage>,
    pub inbound_host: Option<String>,
    pub inbound_port: Option<u16>,
}

impl Default for CoreState {
    fn default() -> Self {
        Self {
            status: CoreStatus::Stopped,
            message: None,
            inbound_host: None,
            inbound_port: None,
        }
    }
}

/// Paths and endpoints needed to manage sing-box.
#[derive(Debug, Clone)]
pub struct CorePaths {
    pub binary: PathBuf,
    /// Extra images that may be the live process when the elevated helper
    /// or Windows launcher starts a protected copy of sing-box (SEC-6).
    pub extra_binaries: Vec<PathBuf>,
    pub config: PathBuf,
    pub log_file: PathBuf,
    pub pid_file: PathBuf,
    /// Mixed inbound shown to UI after Running.
    pub inbound_host: String,
    pub inbound_port: u16,
    /// Clash API listen used for healthcheck (TCP connect).
    pub clash_api_host: String,
    pub clash_api_port: u16,
    /// Bearer token matching `experimental.clash_api.secret`.
    pub clash_api_secret: String,
    /// When true, mixed inbound binds `0.0.0.0` (LAN share); port probe must check wildcard.
    pub allow_lan: bool,
}

impl CorePaths {
    /// Bundled binary plus protected copies that an elevated start may run.
    pub fn adopt_binaries(&self) -> Vec<&Path> {
        let mut out = Vec::with_capacity(self.extra_binaries.len() + 1);
        out.push(self.binary.as_path());
        out.extend(self.extra_binaries.iter().map(PathBuf::as_path));
        out
    }

    pub fn health_endpoints(&self) -> HealthEndpoints {
        HealthEndpoints::new(self.clash_api_host.clone(), self.clash_api_port)
            .with_secret(self.clash_api_secret.clone())
    }
}

/// How reload finished when `Ok`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// SIGHUP (Unix) succeeded, the pid was unchanged, and post-reload health
    /// (TCP + Clash `GET /version`) passed; process kept.
    HotReloaded,
    /// Hot reload failed; process was restarted from `config.json` and is healthy.
    Restarted,
}

/// Operations that may be requested against the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreOp {
    Start,
    Stop,
    Reload,
}

pub fn is_op_allowed(status: CoreStatus, op: CoreOp) -> bool {
    match (status, op) {
        (CoreStatus::Stopped | CoreStatus::Error, CoreOp::Start) => true,
        (CoreStatus::Running, CoreOp::Stop) => true,
        (CoreStatus::Starting, CoreOp::Stop) => true,
        (CoreStatus::Error | CoreStatus::Stopped, CoreOp::Stop) => true, // idempotent
        (CoreStatus::Stopping, CoreOp::Stop) => true,                    // idempotent
        (CoreStatus::Running, CoreOp::Reload) => true,
        (CoreStatus::Starting | CoreStatus::Stopping, _) => false,
        (CoreStatus::Stopped | CoreStatus::Error, CoreOp::Reload) => false,
        (CoreStatus::Running, CoreOp::Start) => false,
    }
}

fn reject_op(status: CoreStatus, op: CoreOp) -> CoreError {
    CoreError::invalid_state(format!("cannot {op:?} while status is {status:?}"))
}

/// Controller with injectable spawn / health / reload for tests.
pub struct CoreController<S: ProcessSpawner = CommandSpawner, H: HealthProbe = TcpHealthProbe> {
    state: CoreState,
    child: Option<Box<dyn ManagedProcess>>,
    spawner: S,
    health: H,
    reloader: Box<dyn ConfigReloader>,
    health_timeout: Duration,
    /// Healthcheck ceiling for a freshly started process: start, restart, and
    /// `adopt_external` (the elevated TUN core). Hot reload uses `health_timeout`.
    spawn_health_timeout: Duration,
    stop_grace: Duration,
    /// Set when reload + restart both failed; shell must restore system proxy.
    needs_proxy_restore: bool,
    /// When set, healthchecks abort early so quit is not blocked by the healthcheck probe.
    health_cancel: Option<Arc<AtomicBool>>,
}

impl Default for CoreController<CommandSpawner, TcpHealthProbe> {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreController<CommandSpawner, TcpHealthProbe> {
    pub fn new() -> Self {
        Self::with_deps(
            CommandSpawner,
            TcpHealthProbe,
            Box::new(SignalReloader),
            HEALTHCHECK_TIMEOUT,
            STOP_GRACE_TIMEOUT,
        )
        .with_spawn_health_timeout(SPAWN_HEALTHCHECK_TIMEOUT)
    }
}

impl<S: ProcessSpawner, H: HealthProbe + 'static> CoreController<S, H> {
    pub fn with_deps(
        spawner: S,
        health: H,
        reloader: Box<dyn ConfigReloader>,
        health_timeout: Duration,
        stop_grace: Duration,
    ) -> Self {
        Self {
            state: CoreState::default(),
            child: None,
            spawner,
            health,
            reloader,
            health_timeout,
            spawn_health_timeout: health_timeout,
            stop_grace,
            needs_proxy_restore: false,
            health_cancel: None,
        }
    }

    /// Override the healthcheck ceiling used after spawning a fresh process.
    /// Defaults to the `health_timeout` passed to [`Self::with_deps`].
    pub fn with_spawn_health_timeout(mut self, timeout: Duration) -> Self {
        self.spawn_health_timeout = timeout;
        self
    }

    /// Install a shared cancel flag checked during healthchecks (desktop quit path).
    pub fn set_health_cancel(&mut self, cancel: Arc<AtomicBool>) {
        self.health_cancel = Some(cancel);
    }

    pub fn state(&self) -> &CoreState {
        &self.state
    }

    pub fn needs_proxy_restore(&self) -> bool {
        self.needs_proxy_restore
    }

    pub fn clear_needs_proxy_restore(&mut self) {
        self.needs_proxy_restore = false;
    }

    /// Enter Starting from Stopped/Error without spawning (for state-guard tests).
    pub fn begin_start(&mut self) -> Result<(), CoreError> {
        if !is_op_allowed(self.state.status, CoreOp::Start) {
            return Err(reject_op(self.state.status, CoreOp::Start));
        }
        self.state.status = CoreStatus::Starting;
        self.state.message = None;
        Ok(())
    }

    /// Adopt an externally started sing-box (TUN slice: the elevated core is
    /// launched by the `CoreCoordinator` helper/`sudo` path). The controller
    /// takes over lifecycle from the pid: writes the pid file, probes Clash
    /// API health, and treats the process as its own child afterwards
    /// (reload / stop / unexpected-exit reaping all work).
    pub fn adopt_external(&mut self, pid: u32, paths: &CorePaths) -> Result<(), CoreError> {
        if !is_op_allowed(self.state.status, CoreOp::Start) {
            return Err(reject_op(self.state.status, CoreOp::Start));
        }
        if !looks_like_singbox_process(pid) {
            tracing::error!(
                pid,
                image = process_image_path(pid).as_deref(),
                "adopt rejected: process image is not named sing-box"
            );
            return Err(CoreError::AdoptRejected(pid));
        }
        if !process_image_matches_any(pid, &paths.adopt_binaries()) {
            tracing::error!(
                pid,
                image = process_image_path(pid).as_deref(),
                candidates = ?paths.adopt_binaries(),
                "adopt rejected: process image does not match a bundled or protected sing-box"
            );
            return Err(CoreError::AdoptRejected(pid));
        }

        self.state.status = CoreStatus::Starting;
        self.state.message = None;
        self.state.inbound_host = None;
        self.state.inbound_port = None;
        self.needs_proxy_restore = false;

        let child: Box<dyn ManagedProcess> = Box::new(PidProcess::new(pid));
        if let Err(err) = write_pid(&paths.pid_file, pid) {
            self.fail(UiMessage::new("core.writePid").with("error", err.to_string()));
            return Err(CoreError::SpawnFailed(format!("write pid: {err}")));
        }
        self.child = Some(child);

        if let Err(err) = self.wait_health_while_running(paths) {
            // Best-effort stop; a root-owned adopted pid may not be signalable
            // from here (the privileged coordinator owns it). The pid file is
            // kept when the kill fails so the failure stays visible.
            let _ = self.kill_child_and_clear_pid(&paths.pid_file);
            let msg = err.to_string();
            self.fail(err.ui_message());
            return Err(match err {
                CoreError::HealthcheckFailed(_) => CoreError::HealthcheckFailed(msg),
                other => other,
            });
        }

        self.state.status = CoreStatus::Running;
        self.state.message = None;
        self.state.inbound_host = Some(paths.inbound_host.clone());
        self.state.inbound_port = Some(paths.inbound_port);
        tracing::info!(
            pid,
            host = %paths.inbound_host,
            port = paths.inbound_port,
            "adopted externally started sing-box (TUN capture)"
        );
        Ok(())
    }

    pub fn start(&mut self, paths: &CorePaths) -> Result<(), CoreError> {
        if !is_op_allowed(self.state.status, CoreOp::Start) {
            return Err(reject_op(self.state.status, CoreOp::Start));
        }

        if !paths.binary.is_file() {
            return Err(CoreError::NotFound(format!(
                "sing-box binary not found at {}",
                paths.binary.display()
            )));
        }

        ensure_listen_ports_free(paths)?;

        self.state.status = CoreStatus::Starting;
        self.state.message = None;
        self.state.inbound_host = None;
        self.state.inbound_port = None;
        self.needs_proxy_restore = false;

        if let Err(err) = self.spawn_and_probe(paths) {
            let msg = err.to_string();
            self.fail(err.ui_message());
            return Err(match err {
                CoreError::HealthcheckFailed(_) => CoreError::HealthcheckFailed(msg),
                CoreError::NotFound(_) => err,
                CoreError::SpawnFailed(_) => CoreError::SpawnFailed(msg),
                other => other,
            });
        }

        self.state.status = CoreStatus::Running;
        self.state.message = None;
        self.state.inbound_host = Some(paths.inbound_host.clone());
        self.state.inbound_port = Some(paths.inbound_port);
        tracing::info!(
            host = %paths.inbound_host,
            port = paths.inbound_port,
            "sing-box ready on {}:{}",
            paths.inbound_host,
            paths.inbound_port
        );
        Ok(())
    }

    pub fn stop(&mut self, pid_file: &Path) -> Result<(), CoreError> {
        match self.state.status {
            CoreStatus::Stopping => {
                // Spec: stop is best-effort idempotent. An in-flight stop
                // owns the transition; a second call must not reject.
                return Ok(());
            }
            CoreStatus::Starting => {
                self.state.status = CoreStatus::Stopping;
                return match self.kill_child_and_clear_pid(pid_file) {
                    Ok(()) => {
                        self.state.status = CoreStatus::Stopped;
                        self.state.message = None;
                        self.clear_inbound();
                        self.needs_proxy_restore = false;
                        Ok(())
                    }
                    Err(err) => {
                        self.fail(UiMessage::new("core.stopFailed").with("error", err.to_string()));
                        Err(err)
                    }
                };
            }
            CoreStatus::Stopped if self.child.is_none() => {
                let _ = clear_pid(pid_file);
                self.clear_inbound();
                return Ok(());
            }
            CoreStatus::Stopped | CoreStatus::Running | CoreStatus::Error => {}
        }

        self.state.status = CoreStatus::Stopping;
        match self.kill_child_and_clear_pid(pid_file) {
            Ok(()) => {
                self.state.status = CoreStatus::Stopped;
                self.state.message = None;
                self.clear_inbound();
                self.needs_proxy_restore = false;
                Ok(())
            }
            Err(err) => {
                // The process could not be terminated (e.g. an adopted
                // root-owned pid that only the privileged coordinator may
                // signal). Never report Stopped while it may still run.
                self.fail(UiMessage::new("core.stopFailed").with("error", err.to_string()));
                Err(err)
            }
        }
    }

    /// Hot-reload via SIGHUP (Unix): sing-box rebuilds itself from `config.json`
    /// in place, keeping the process alive. On failure restart the process
    /// **without** touching system proxy.
    ///
    /// If restart also fails → `Error` and `needs_proxy_restore() == true` for the shell.
    pub fn reload(&mut self, paths: &CorePaths) -> Result<ReloadOutcome, CoreError> {
        if !is_op_allowed(self.state.status, CoreOp::Reload) {
            return Err(reject_op(self.state.status, CoreOp::Reload));
        }

        let signal_result = match self.child.as_mut() {
            Some(child) => self.reloader.reload(child.as_mut()),
            None => Err(CoreError::SpawnFailed(
                "no managed sing-box process to reload".into(),
            )),
        };

        match signal_result {
            Ok(()) => {
                let pid_before = self.child.as_ref().map(|c| c.id());
                match self.wait_health(&paths.health_endpoints()) {
                    Ok(()) => {
                        let still_same = self.child.as_mut().is_some_and(|child| {
                            child.id() == pid_before.unwrap_or(child.id())
                                && matches!(child.try_wait(), Ok(None))
                        });
                        if still_same {
                            tracing::info!("sing-box hot reload ok");
                            return Ok(ReloadOutcome::HotReloaded);
                        }
                        tracing::warn!(
                            "reload signal ok but pid changed or exited; restarting process"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "reload signal ok but healthcheck failed; restarting process"
                        );
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "signal reload failed; restarting process");
            }
        }

        self.restart_in_place(paths)
    }

    /// Stop child and start again from `config.json`. Does **not** restore system proxy.
    fn restart_in_place(&mut self, paths: &CorePaths) -> Result<ReloadOutcome, CoreError> {
        // Keep logical Running intent until success/failure; tear down process only.
        // A failed kill (e.g. an adopted root-owned pid that only the privileged
        // coordinator may signal) aborts the restart: spawning a second core while
        // the original still owns the TUN adapter must never happen.
        if let Err(err) = self.kill_child_and_clear_pid(&paths.pid_file) {
            let msg = err.to_string();
            self.fail(err.ui_message());
            self.needs_proxy_restore = true;
            return Err(match err {
                CoreError::HealthcheckFailed(_) => CoreError::HealthcheckFailed(msg),
                other => other,
            });
        }

        #[cfg(windows)]
        {
            std::thread::sleep(WINDOWS_PORT_RELEASE_WAIT);
        }

        match self.spawn_and_probe(paths) {
            Ok(()) => {
                self.state.status = CoreStatus::Running;
                self.state.message = None;
                self.state.inbound_host = Some(paths.inbound_host.clone());
                self.state.inbound_port = Some(paths.inbound_port);
                self.needs_proxy_restore = false;
                tracing::info!("sing-box restarted after reload failure");
                Ok(ReloadOutcome::Restarted)
            }
            Err(err) => {
                let msg = err.to_string();
                self.fail(err.ui_message());
                self.needs_proxy_restore = true;
                Err(match err {
                    CoreError::HealthcheckFailed(_) => CoreError::HealthcheckFailed(msg),
                    other => other,
                })
            }
        }
    }

    fn spawn_and_probe(&mut self, paths: &CorePaths) -> Result<(), CoreError> {
        let child = match self
            .spawner
            .spawn(&paths.binary, &paths.config, &paths.log_file)
        {
            Ok(c) => c,
            Err(err) => {
                return Err(err);
            }
        };

        let pid = child.id();
        if let Err(err) = write_pid(&paths.pid_file, pid) {
            let mut child = child;
            let _ = stop_process(child.as_mut(), Duration::from_millis(200));
            let _ = clear_pid(&paths.pid_file);
            return Err(CoreError::SpawnFailed(format!("write pid: {err}")));
        }

        self.child = Some(child);

        if let Err(err) = self.wait_health_while_running(paths) {
            let _ = self.kill_child_and_clear_pid(&paths.pid_file);
            return Err(err);
        }
        Ok(())
    }

    /// Probe clash API while watching for an early sing-box exit (config/bind errors).
    fn wait_health_while_running(&mut self, paths: &CorePaths) -> Result<(), CoreError> {
        let endpoints = paths.health_endpoints();

        // Unit tests inject Immediate/Failing/Sequence probes and leave `health_cancel`
        // unset; run the probe on a helper thread so we can still poll for early exit
        // without needing a real TCP listener or consuming SequenceHealthProbe twice.
        if self.health_cancel.is_none() {
            if let Some(err) = self.early_exit_health_error(paths) {
                return Err(err);
            }
            let probe = self.health.clone();
            let ep = endpoints.clone();
            let timeout = self.spawn_health_timeout;
            // Lets an early exit stop the detached probe thread instead of
            // leaving it to poll the port for the full spawn ceiling.
            let abandon = Arc::new(AtomicBool::new(false));
            let probe_abandon = Arc::clone(&abandon);
            let handle = std::thread::spawn(move || {
                probe.wait_healthy_until(&ep, timeout, Some(&probe_abandon))
            });
            loop {
                if let Some(err) = self.early_exit_health_error(paths) {
                    // The probe thread sees the flag within one poll interval and exits.
                    abandon.store(true, std::sync::atomic::Ordering::SeqCst);
                    return Err(err);
                }
                if handle.is_finished() {
                    return match handle.join().unwrap_or_else(|_| {
                        Err(CoreError::HealthcheckFailed(
                            "health probe thread panicked".into(),
                        ))
                    }) {
                        Ok(()) => Ok(()),
                        Err(err) => {
                            Err(self.healthcheck_err_with_exit_hint(paths, err.to_string()))
                        }
                    };
                }
                std::thread::sleep(HEALTHCHECK_POLL_INTERVAL);
            }
        }

        let deadline = Instant::now() + self.spawn_health_timeout;
        let mut last_err = String::from("not attempted");

        while Instant::now() < deadline {
            if self
                .health_cancel
                .as_ref()
                .is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst))
            {
                return Err(CoreError::HealthcheckFailed(
                    "cancelled while waiting for clash API".into(),
                ));
            }

            if let Some(err) = self.early_exit_health_error(paths) {
                return Err(err);
            }

            match health::tcp_connect_once(&endpoints) {
                Ok(()) => match self.health.probe_http(&endpoints) {
                    Ok(()) => return Ok(()),
                    Err(e) => last_err = e.to_string(),
                },
                Err(e) => last_err = e,
            }
            std::thread::sleep(HEALTHCHECK_POLL_INTERVAL);
        }

        Err(self.healthcheck_err_with_exit_hint(
            paths,
            format!(
                "timeout after {}ms waiting for {}:{}: {last_err}",
                self.spawn_health_timeout.as_millis(),
                endpoints.host,
                endpoints.port
            ),
        ))
    }

    fn early_exit_health_error(&mut self, paths: &CorePaths) -> Option<CoreError> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(code)) => {
                let excerpt = singbox_log_failure_excerpt(&paths.log_file);
                Some(CoreError::HealthcheckFailed(format!(
                    "sing-box exited immediately after start (code {code}){}",
                    if excerpt.is_empty() {
                        String::new()
                    } else {
                        format!(": {excerpt}")
                    }
                )))
            }
            Ok(None) => None,
            Err(e) => Some(CoreError::SpawnFailed(format!("try_wait: {e}"))),
        }
    }

    fn healthcheck_err_with_exit_hint(&mut self, paths: &CorePaths, base: String) -> CoreError {
        if let Some(err) = self.early_exit_health_error(paths) {
            return err;
        }
        let excerpt = singbox_log_failure_excerpt(&paths.log_file);
        if excerpt.is_empty() {
            CoreError::HealthcheckFailed(base)
        } else {
            CoreError::HealthcheckFailed(format!("{base}; {excerpt}"))
        }
    }

    fn wait_health(&self, endpoints: &crate::HealthEndpoints) -> Result<(), CoreError> {
        self.health.wait_healthy_until(
            endpoints,
            self.health_timeout,
            self.health_cancel.as_deref(),
        )
    }

    /// On app start: if pid file points at a live process whose image is one
    /// of `cores` (bundled or protected sing-box), kill it and enter Stopped.
    /// Basename-only matching is not enough: pid reuse can point at a
    /// foreign `sing-box`. A live matching pid that cannot be signalled
    /// (root-owned elevated core) keeps the pid file and returns an error
    /// so TUN recovery (or a later privileged stop) can converge it.
    pub fn reclaim_orphan_pid(
        &mut self,
        pid_file: &Path,
        cores: &[&Path],
    ) -> Result<(), CoreError> {
        let Some(pid) =
            read_pid(pid_file).map_err(|e| CoreError::SpawnFailed(format!("read pid: {e}")))?
        else {
            return Ok(());
        };

        if pid_is_alive(pid) {
            if process_image_matches_any(pid, cores) {
                tracing::warn!(pid, "reclaiming orphan sing-box pid");
                if !force_kill_pid(pid) {
                    return Err(CoreError::SpawnFailed(format!(
                        "orphan sing-box pid {pid} is not signalable (root-owned elevated core?); pid file kept for recovery"
                    )));
                }
            } else {
                tracing::warn!(
                    pid,
                    "pid file points at unrelated process; clearing pid file only"
                );
            }
        }
        let _ = clear_pid(pid_file);
        self.child = None;
        self.state.status = CoreStatus::Stopped;
        self.clear_inbound();
        Ok(())
    }

    fn kill_child_and_clear_pid(&mut self, pid_file: &Path) -> Result<(), CoreError> {
        if self.child.is_some() {
            // Keep the handle until termination is confirmed. An adopted
            // root-owned process may reject the signal; dropping the handle
            // would make the controller forget a still-running core.
            let stop_result = {
                let child = self.child.as_mut().expect("child checked above");
                stop_process(child.as_mut(), self.stop_grace)
            };
            stop_result?;
            self.child = None;
        }
        clear_pid(pid_file).map_err(|e| CoreError::SpawnFailed(format!("clear pid: {e}")))?;
        Ok(())
    }

    fn fail(&mut self, message: impl Into<UiMessage>) {
        self.state.status = CoreStatus::Error;
        self.state.message = Some(message.into());
        self.clear_inbound();
    }

    fn clear_inbound(&mut self) {
        self.state.inbound_host = None;
        self.state.inbound_port = None;
    }

    /// If the managed child exited unexpectedly, transition to `Error` and clear pid file.
    /// Returns `true` when the child was reaped.
    pub fn reap_exited_child(&mut self, pid_file: &Path) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(code)) => {
                self.child = None;
                let _ = clear_pid(pid_file);
                if self.state.status == CoreStatus::Running {
                    self.state.status = CoreStatus::Error;
                    self.state.message = Some(
                        UiMessage::new("core.exitedUnexpectedly").with("code", code.to_string()),
                    );
                    self.clear_inbound();
                }
                true
            }
            Ok(None) | Err(_) => false,
        }
    }
}

/// Object-safe facade for shell orchestration / tests.
pub trait CoreHandle: Send {
    fn state(&self) -> CoreState;
    fn start(&mut self, paths: &CorePaths) -> Result<(), CoreError>;
    fn stop(&mut self, pid_file: &Path) -> Result<(), CoreError>;
    fn reload(&mut self, paths: &CorePaths) -> Result<ReloadOutcome, CoreError>;
    fn needs_proxy_restore(&self) -> bool;
    fn clear_needs_proxy_restore(&mut self);
    fn reap_exited_child(&mut self, pid_file: &Path) -> bool;
    fn adopt_external(&mut self, pid: u32, paths: &CorePaths) -> Result<(), CoreError>;
    /// Reclaim an orphan sing-box left by a previous session (startup; see
    /// `CoreController::reclaim_orphan_pid`). `cores` are the bundled and
    /// protected images that may still be running.
    fn reclaim_orphan_pid(&mut self, pid_file: &Path, cores: &[&Path]) -> Result<(), CoreError>;
}

impl<S: ProcessSpawner + 'static, H: HealthProbe + 'static> CoreHandle for CoreController<S, H> {
    fn state(&self) -> CoreState {
        self.state().clone()
    }

    fn start(&mut self, paths: &CorePaths) -> Result<(), CoreError> {
        CoreController::start(self, paths)
    }

    fn stop(&mut self, pid_file: &Path) -> Result<(), CoreError> {
        CoreController::stop(self, pid_file)
    }

    fn reload(&mut self, paths: &CorePaths) -> Result<ReloadOutcome, CoreError> {
        CoreController::reload(self, paths)
    }

    fn needs_proxy_restore(&self) -> bool {
        CoreController::needs_proxy_restore(self)
    }

    fn clear_needs_proxy_restore(&mut self) {
        CoreController::clear_needs_proxy_restore(self);
    }

    fn reap_exited_child(&mut self, pid_file: &Path) -> bool {
        CoreController::reap_exited_child(self, pid_file)
    }

    fn adopt_external(&mut self, pid: u32, paths: &CorePaths) -> Result<(), CoreError> {
        CoreController::adopt_external(self, pid, paths)
    }

    fn reclaim_orphan_pid(&mut self, pid_file: &Path, cores: &[&Path]) -> Result<(), CoreError> {
        CoreController::reclaim_orphan_pid(self, pid_file, cores)
    }
}

/// Reclaim leftover sing-box processes from previous app sessions whose pid
/// file is missing or was cleared before the process was terminated (e.g. the
/// app was killed mid-teardown, so the record of the still-running core is
/// gone). Scans `ps` for sing-box processes running `run -c <config_path>`
/// and terminates the ones this user may signal (user-owned). Root-owned
/// elevated cores are not signalable here and keep the pid-file / privileged
/// daemon reclaim path. Returns how many processes were reclaimed.
///
/// `-ww` disables BSD `ps`'s terminal-width truncation of the `command`
/// field: the config path sits at the tail of the command line, and a line
/// cut before it would silently skip a leftover core.
pub fn reclaim_orphan_cores_with_config(config_path: &Path) -> usize {
    #[cfg(unix)]
    {
        let config = config_path.to_string_lossy();
        let Ok(output) = std::process::Command::new("ps")
            .args(["-axww", "-o", "pid=,command="])
            .output()
        else {
            return 0;
        };
        let mut reclaimed = 0;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.trim().splitn(2, ' ');
            let Ok(pid) = fields.next().unwrap_or("").trim().parse::<u32>() else {
                continue;
            };
            let command = fields.next().unwrap_or("");
            if !is_reclaimable_core_command(command, config.as_ref()) {
                continue;
            }
            // Only processes this user may signal (kill(pid, 0) == 0) are
            // terminated here; EPERM means a root-owned elevated core, which
            // the privileged daemon reclaims via the pid file.
            if !pid_is_alive(pid) {
                continue;
            }
            // SAFETY: `kill(pid, 0)` only probes for existence.
            let rc = unsafe { libc::kill(pid as i32, 0) };
            if rc != 0 {
                continue;
            }
            tracing::warn!(
                pid,
                "reclaiming orphan sing-box core running this installation's config (no pid file)"
            );
            if force_kill_pid(pid) {
                // The kill is asynchronous; wait briefly so the auto-start's
                // port probe cannot race a listener that is still closing.
                let deadline = std::time::Instant::now() + Duration::from_secs(1);
                while std::time::Instant::now() < deadline && pid_is_alive(pid) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                reclaimed += 1;
            }
        }
        reclaimed
    }
    #[cfg(windows)]
    {
        reclaim_orphan_cores_windows(config_path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = config_path;
        0
    }
}

/// Whether `config` appears in `command` as a whitespace- or quote-delimited
/// argument. The path itself may contain spaces; only the boundaries around
/// the match must be argument delimiters, so an occurrence embedded in a
/// longer argument is not treated as an own argument.
fn config_is_own_argument(command: &str, config: &str) -> bool {
    let mut search_from = 0;
    while let Some(rel) = command[search_from..].find(config) {
        let start = search_from + rel;
        let end = start + config.len();
        let before = command[..start].chars().next_back();
        let after = command[end..].chars().next();
        let delim_ok = |c: Option<char>| match c {
            None => true,
            Some(ch) => ch.is_whitespace() || ch == '"' || ch == '\'',
        };
        if delim_ok(before) && delim_ok(after) {
            return true;
        }
        search_from = end;
    }
    false
}

/// `sing-box run -c <config>` (Unix `ps` or a Windows process command line).
fn is_reclaimable_core_command(command: &str, config: &str) -> bool {
    image_basename_is_singbox(command)
        && command.split_whitespace().any(|a| a == "run")
        && command.split_whitespace().any(|a| a == "-c")
        && config_is_own_argument(command, config)
}

#[cfg(windows)]
fn reclaim_orphan_cores_windows(config_path: &Path) -> usize {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let config = config_path.to_string_lossy();
    let self_pid = std::process::id();
    // SAFETY: snapshot and entry are plain OS structs; `entry.dwSize` is set
    // before the walk and the handle is closed below.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == (-1isize as _) {
            return 0;
        }
        let mut entry = std::mem::zeroed::<PROCESSENTRY32W>();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut reclaimed = 0;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let pid = entry.th32ProcessID;
            if pid != 0 && pid != self_pid {
                if let Some(command) = process_command_line(pid) {
                    if is_reclaimable_core_command(&command, config.as_ref()) && pid_is_alive(pid) {
                        tracing::warn!(
                            pid,
                            "reclaiming orphan sing-box core running this installation's config (no pid file)"
                        );
                        if force_kill_pid(pid) {
                            let deadline = std::time::Instant::now() + Duration::from_secs(1);
                            while std::time::Instant::now() < deadline && pid_is_alive(pid) {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            reclaimed += 1;
                        }
                    }
                }
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        reclaimed
    }
}

#[cfg(windows)]
fn process_command_line(pid: u32) -> Option<String> {
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    // SAFETY: query-only access; the out-struct is `repr(C)` and its size is
    // checked against the buffer before the raw read.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut needed: u32 = 0;
        let _ = NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
        if needed == 0 {
            CloseHandle(handle);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let status = NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        CloseHandle(handle);
        if status < 0 {
            return None;
        }
        if buf.len() < std::mem::size_of::<UnicodeString>() {
            return None;
        }
        let us = &*(buf.as_ptr() as *const UnicodeString);
        if us.buffer.is_null() || us.length == 0 {
            return None;
        }
        let units = (us.length as usize) / 2;
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(
            us.buffer, units,
        )))
    }
}

#[cfg(test)]
impl<S: ProcessSpawner, H: HealthProbe + 'static> CoreController<S, H> {
    /// Test helper: simulate a running core whose child already exited.
    pub(crate) fn inject_exited_child_for_test(&mut self) {
        struct ExitedChild;
        impl ManagedProcess for ExitedChild {
            fn id(&self) -> u32 {
                1
            }
            fn request_terminate(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn force_kill(&mut self) -> std::io::Result<()> {
                Ok(())
            }
            fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
                Ok(Some(1))
            }
        }
        self.child = Some(Box::new(ExitedChild));
        self.state.status = CoreStatus::Running;
        self.state.inbound_host = Some("127.0.0.1".into());
        self.state.inbound_port = Some(17890);
    }
}

fn ensure_listen_ports_free(paths: &CorePaths) -> Result<(), CoreError> {
    // Probe the hosts we will healthcheck / show in the UI. allow_lan binds mixed on
    // 0.0.0.0, but a listener on that port is still reachable via 127.0.0.1.
    let checks = [
        ("mixed", paths.inbound_host.as_str(), paths.inbound_port),
        (
            "clash API",
            paths.clash_api_host.as_str(),
            paths.clash_api_port,
        ),
    ];
    for (label, host, port) in checks {
        if tcp_port_is_in_use(host, port) {
            // Only the mixed port is a Settings field; the desktop shell moves
            // the Clash API port itself before starting the core.
            let hint = if label == "mixed" {
                "quit the program holding it (e.g. another proxy app) or change the port in Settings"
            } else {
                "quit the program holding it (e.g. another proxy app) and try again"
            };
            return Err(CoreError::SpawnFailed(format!(
                "{label} port {host}:{port} is already in use; {hint}"
            )));
        }
    }
    // Only when LAN share is on does sing-box bind 0.0.0.0; probing wildcard while
    // allow_lan is off false-positives if another process holds the port on a
    // non-probe address (e.g. another loopback alias or a LAN NIC).
    if paths.allow_lan && !tcp_bind_available("0.0.0.0", paths.inbound_port) {
        return Err(CoreError::SpawnFailed(format!(
            "mixed port {}:{} could not be bound (likely in use); quit the program holding it or change the port in Settings",
            "0.0.0.0", paths.inbound_port
        )));
    }
    Ok(())
}

fn singbox_log_failure_excerpt(log_file: &Path) -> String {
    let Ok(mut file) = File::open(log_file) else {
        return String::new();
    };
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return String::new();
    };
    let window = 8 * 1024u64;
    let start = len.saturating_sub(window);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return String::new();
    }
    // A fixed byte window may start mid-character; skip leading UTF-8 continuations.
    let text = String::from_utf8_lossy(skip_partial_utf8_prefix(&raw));
    let clean = strip_ansi_light(&text);
    clean
        .lines()
        .rev()
        .find(|line| {
            let upper = line.to_ascii_uppercase();
            upper.contains("FATAL") || upper.contains("BIND:") || upper.contains("LISTEN ")
        })
        .map(|line| line.trim().to_string())
        .unwrap_or_default()
}

/// Skip leading UTF-8 continuation bytes so a mid-rune window still decodes.
fn skip_partial_utf8_prefix(bytes: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < bytes.len() && bytes[i] & 0xc0 == 0x80 {
        i += 1;
    }
    &bytes[i..]
}

fn strip_ansi_light(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c2 in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c2) {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn looks_like_singbox_process(pid: u32) -> bool {
    process_image_path(pid).is_some_and(|path| image_basename_is_singbox(&path))
}

/// True when the command image's file name is `sing-box` / `sing-box.exe`.
/// Substring matches (`not-sing-box`, `sing-box-wrapper`) are refused.
/// A Unix shebang leftover may be represented as `sh /path/sing-box …`
/// in synthetic test strings; that script path is accepted. `sh -c '…
/// sing-box …'` is not (argv1 is `-c`).
fn image_basename_is_singbox(image: &str) -> bool {
    let exe = adopt_image_exe_path(image);
    if path_last_segment_is_singbox(exe) {
        return true;
    }
    argv0_is_unix_interpreter(exe)
        && shebang_script_path(image)
            .is_some_and(|script| path_last_segment_is_singbox(Path::new(script)))
}

fn path_last_segment_is_singbox(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    // Unix `Path` does not split on `\`, so Windows images still need a
    // last-segment check here (unit tests and mixed host strings).
    let name = raw.rsplit(['\\', '/']).next().unwrap_or("");
    name.eq_ignore_ascii_case("sing-box") || name.eq_ignore_ascii_case("sing-box.exe")
}

fn argv0_is_unix_interpreter(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let name = raw.rsplit(['\\', '/']).next().unwrap_or("");
    matches!(name, "sh" | "bash" | "dash" | "zsh" | "busybox" | "env")
}

/// argv1 when it is a script path, not a flag (`-c`, `--norc`, …).
fn shebang_script_path(image: &str) -> Option<&str> {
    let trimmed = image.trim();
    let after_argv0 = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        rest.get(end + 1..)?
    } else if looks_like_windows_image_path(trimmed) {
        return None;
    } else {
        let tok_len = trimmed.split_whitespace().next()?.len();
        trimmed.get(tok_len..)?
    };
    let rest = after_argv0.trim_start();
    if rest.is_empty() {
        return None;
    }
    let script = if let Some(inner) = rest.strip_prefix('"') {
        let end = inner.find('"')?;
        &inner[..end]
    } else {
        rest.split_whitespace().next()?
    };
    if script.starts_with('-') {
        None
    } else {
        Some(script)
    }
}

/// Executable image path of `pid`, used for adopt identity checks.
/// Unix uses `proc_pidpath` (macOS) or `/proc/{pid}/exe` (Linux), not
/// `ps -o command=` (argv0 is forgeable via `exec -a`). Windows uses
/// `QueryFullProcessImageNameW`.
pub(crate) fn process_image_path(pid: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos_proc_pidpath(pid)
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // SAFETY: query-only access; the buffer is sized by `size` and the handle is closed once.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..size as usize]))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
fn macos_proc_pidpath(pid: u32) -> Option<String> {
    // proc_pidpath writes a NUL-terminated POSIX path. 4 * MAXPATHLEN is
    // PROC_PIDPATHINFO_MAXSIZE.
    let mut buf = [0u8; 4096];
    // SAFETY: `proc_pidpath` writes at most `buf.len()` bytes into `buf`.
    let n = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if n <= 0 {
        return None;
    }
    let n = n as usize;
    let end = n.min(buf.len());
    std::str::from_utf8(&buf[..end]).ok().map(str::to_string)
}

fn process_image_matches_any(pid: u32, cores: &[&Path]) -> bool {
    let existing: Vec<&Path> = cores.iter().copied().filter(|p| p.is_file()).collect();
    if existing.is_empty() {
        return false;
    }
    let Some(image) = process_image_path(pid) else {
        return false;
    };
    existing
        .iter()
        .any(|core| process_image_string_matches_core(&image, core))
}

/// Windows `QueryFullProcessImageNameW` is the exe path and may contain
/// spaces (`C:\Program Files\...`). Unix `proc_pidpath` / `/proc/pid/exe`
/// is also a path (no argv). Synthetic unit-test strings may still be
/// `exe args...`.
fn adopt_image_exe_path(image: &str) -> &Path {
    let trimmed = image.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return Path::new(&rest[..end]);
        }
    }
    if looks_like_windows_image_path(trimmed) {
        Path::new(trimmed)
    } else {
        Path::new(trimmed.split_whitespace().next().unwrap_or(trimmed))
    }
}

fn looks_like_windows_image_path(image: &str) -> bool {
    let bytes = image.as_bytes();
    (bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || image.starts_with("\\\\")
        || image.starts_with("//")
}

/// Whether `image` names the same executable as `core`.
///
/// Canonical paths win. When either path cannot be canonicalized, the
/// comparison falls back to the path strings, so a replaced or unreadable
/// copy still matches the binary this install started.
pub fn process_image_string_matches_core(image: &str, core: &Path) -> bool {
    let image_path = adopt_image_exe_path(image);
    if let (Ok(left), Ok(right)) = (image_path.canonicalize(), core.canonicalize()) {
        return left == right;
    }
    let left = image_path.to_string_lossy().replace('/', "\\");
    let right = core.to_string_lossy().replace('/', "\\");
    left.eq_ignore_ascii_case(&right)
}

/// Best-effort kill of a pid; returns whether the TERM signal was delivered.
/// An EPERM on a root-owned pid returns `false` so the caller does not
/// pretend the process was reclaimed.
fn force_kill_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `kill(SIGTERM)` takes a pid and signal only, touching no memory.
        let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if rc != 0 {
            return false;
        }
        // SAFETY: `kill(SIGKILL)` takes a pid and signal only, touching no memory.
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
        true
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .creation_flags(0x08000000)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_pid;
    use std::fs;
    use std::sync::atomic::Ordering;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-core-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn marker_binary(dir: &Path) -> PathBuf {
        let bin = dir.join("sing-box");
        fs::write(&bin, b"#!/bin/true\n").expect("bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&bin, perms).unwrap();
        }
        bin
    }

    /// How [`install_singbox_stub`] produced the file at `path`.
    #[cfg(unix)]
    enum SingboxStubKind {
        /// Tiny C program that blocks in `pause()`. It ignores argv.
        Pause,
        /// Copy of `sleep`. Ubuntu 26.04's coreutils is one multicall binary
        /// and only stays up when `argv[0]` is `sleep`. `posix_spawn` can
        /// drop `CommandExt::arg0`, so the spawn path forces fork/exec.
        Sleep,
    }

    /// Live stub whose executable image is the file at `path`.
    ///
    /// The image has to be a real binary under the `sing-box` name:
    /// `/proc/<pid>/exe` and `proc_pidpath` report the exec'd file, so a
    /// symlink or a shell script would report `sleep` / `sh` instead.
    #[cfg(unix)]
    fn install_singbox_stub(path: &Path) -> SingboxStubKind {
        if compile_pause_stub(path) {
            return SingboxStubKind::Pause;
        }
        install_sleep_copy(path);
        SingboxStubKind::Sleep
    }

    /// Compile a sleeper into `path`. Returns false when no C compiler is
    /// available; callers then copy `sleep` instead.
    #[cfg(unix)]
    fn compile_pause_stub(path: &Path) -> bool {
        let src = path.with_file_name("sing-box-stub.c");
        if fs::write(
            &src,
            b"#include <unistd.h>\nint main(void){for(;;) pause();}\n",
        )
        .is_err()
        {
            return false;
        }
        for cc in ["cc", "gcc", "clang"] {
            let Ok(status) = std::process::Command::new(cc)
                .arg("-O0")
                .arg("-o")
                .arg(path)
                .arg(&src)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            else {
                continue;
            };
            if status.success() && path.is_file() {
                let _ = fs::remove_file(&src);
                return true;
            }
        }
        let _ = fs::remove_file(&src);
        false
    }

    #[cfg(unix)]
    fn install_sleep_copy(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|candidate| Path::new(candidate).is_file())
            .expect("sleep binary");
        fs::copy(sleep, path).expect("copy sleep as sing-box");
        let mut perm = fs::metadata(path).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(path, perm).unwrap();
    }

    #[cfg(unix)]
    fn spawn_singbox_stub(path: &Path, kind: SingboxStubKind) -> std::process::Child {
        let mut cmd = std::process::Command::new(path);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if matches!(kind, SingboxStubKind::Sleep) {
            use std::os::unix::process::CommandExt;
            // `pre_exec` disables `posix_spawn`, which has been observed to
            // ignore `arg0` and leave Ubuntu 26.04 coreutils looking at the
            // duration (`unknown program '8'`).
            // SAFETY: the hook runs in the forked child before exec, touches
            // no shared memory, and always returns Ok.
            unsafe {
                cmd.arg0("sleep").arg("30").pre_exec(|| Ok(()));
            }
        }
        cmd.spawn().expect("spawn sing-box stub")
    }

    /// Free loopback port for tests. Suite-wide counter in a fixed range
    /// below the OS ephemeral range (Linux default 32768+, macOS / Windows
    /// 49152+), so a concurrent test's `:0` bind can never land on it; the
    /// counter is serialized, so parallel tests never pick the same port.
    /// Candidates held by an external process are probed and skipped.
    fn free_loopback_port() -> u16 {
        const RANGE_START: u32 = 20_000;
        const RANGE_END: u32 = 23_000;
        static NEXT: std::sync::Mutex<u32> = std::sync::Mutex::new(RANGE_START);
        let mut next = NEXT.lock().expect("port counter lock");
        for _ in RANGE_START..RANGE_END {
            let port = *next as u16;
            *next = if *next + 1 >= RANGE_END {
                RANGE_START
            } else {
                *next + 1
            };
            if !tcp_port_is_in_use("127.0.0.1", port) {
                return port;
            }
        }
        panic!("no free loopback port in {RANGE_START}..{RANGE_END}");
    }

    fn paths_in(dir: &Path, binary: PathBuf) -> CorePaths {
        let inbound_port = free_loopback_port();
        let mut clash_api_port = free_loopback_port();
        while clash_api_port == inbound_port {
            clash_api_port = free_loopback_port();
        }
        CorePaths {
            binary,
            extra_binaries: Vec::new(),
            config: dir.join("config.json"),
            log_file: dir.join("logs/sing-box.log"),
            pid_file: dir.join("sing-box.pid"),
            inbound_host: "127.0.0.1".into(),
            inbound_port,
            clash_api_host: "127.0.0.1".into(),
            clash_api_port,
            clash_api_secret: String::new(),
            allow_lan: false,
        }
    }

    fn mock_ctrl<S: ProcessSpawner, H: HealthProbe + 'static>(
        spawner: S,
        health: H,
        reloader: MockReloader,
    ) -> CoreController<S, H> {
        CoreController::with_deps(
            spawner,
            health,
            Box::new(reloader),
            Duration::from_millis(50),
            Duration::from_millis(50),
        )
    }

    #[test]
    fn adopt_external_rejects_this_process_pid() {
        let dir = temp_root("adopt");
        let paths = paths_in(&dir, PathBuf::from("/nope"));
        let mut core = CoreController::new();
        let err = core
            .adopt_external(std::process::id(), &paths)
            .expect_err("test process is not sing-box");
        assert!(matches!(err, CoreError::AdoptRejected(_)));
        assert_eq!(err.code(), ice_types::ErrorCode::CoreAdoptRejected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_image_exe_path_keeps_windows_program_files_spaces() {
        assert_eq!(
            adopt_image_exe_path(r"C:\Program Files\ice-box\sing-box.exe"),
            Path::new(r"C:\Program Files\ice-box\sing-box.exe")
        );
        assert_eq!(
            adopt_image_exe_path(r#" "C:\Program Files\ice-box\sing-box.exe" "#),
            Path::new(r"C:\Program Files\ice-box\sing-box.exe")
        );
        assert_eq!(
            adopt_image_exe_path("/opt/ice-box/sing-box run -c /tmp/config.json"),
            Path::new("/opt/ice-box/sing-box")
        );
    }

    #[test]
    fn process_image_string_matches_core_accepts_program_files_path() {
        let protected = Path::new(r"C:\Program Files\ice-box\sing-box.exe");
        assert!(process_image_string_matches_core(
            r"C:\Program Files\ice-box\sing-box.exe",
            protected
        ));
        assert!(process_image_string_matches_core(
            r"c:\program files\ice-box\sing-box.exe",
            protected
        ));
        // First-token split used to turn this into `C:\Program` and reject.
        assert_ne!(
            Path::new(
                r"C:\Program Files\ice-box\sing-box.exe"
                    .split_whitespace()
                    .next()
                    .unwrap()
            ),
            protected
        );
    }

    #[cfg(unix)]
    #[test]
    fn adopt_external_accepts_live_process_named_sing_box() {
        let dir = temp_root("adopt-live");
        let bin = dir.join("sing-box");
        let kind = install_singbox_stub(&bin);
        let mut child = spawn_singbox_stub(&bin, kind);
        let pid = child.id();
        let paths = paths_in(&dir, bin.clone());
        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        let adopted = core.adopt_external(pid, &paths);
        if adopted.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        adopted.expect("adopt live process whose image is named sing-box");
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = core.stop(&paths.pid_file);
        let _ = child.wait();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn reclaim_orphan_pid_requires_process_image_match() {
        let dir = temp_root("reclaim-image");
        let other = temp_root("reclaim-other");
        let ours = dir.join("sing-box");
        let foreign = other.join("sing-box");
        // Copy (do not symlink): canonicalize must distinguish the two images.
        let ours_kind = install_singbox_stub(&ours);
        let foreign_kind = install_singbox_stub(&foreign);

        let mut foreign_child = spawn_singbox_stub(&foreign, foreign_kind);
        let foreign_pid = foreign_child.id();
        let pid_file = dir.join("sing-box.pid");
        write_pid(&pid_file, foreign_pid).unwrap();
        let mut core = CoreController::new();
        core.reclaim_orphan_pid(&pid_file, &[ours.as_path()])
            .expect("unrelated sing-box must not be killed");
        assert!(
            pid_is_alive(foreign_pid),
            "foreign process named sing-box must survive a basename-only pid file"
        );
        let _ = foreign_child.kill();
        let _ = foreign_child.wait();

        let mut ours_child = spawn_singbox_stub(&ours, ours_kind);
        let ours_pid = ours_child.id();
        write_pid(&pid_file, ours_pid).unwrap();
        core.reclaim_orphan_pid(&pid_file, &[ours.as_path()])
            .expect("matching image must be reclaimed");
        let _ = ours_child.wait();
        assert!(
            !pid_is_alive(ours_pid),
            "our process must be terminated after image-matched reclaim"
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other);
    }

    #[test]
    fn illegal_transitions_leave_state_unchanged() {
        let cases = [
            (CoreStatus::Stopped, CoreOp::Reload),
            (CoreStatus::Error, CoreOp::Reload),
            (CoreStatus::Starting, CoreOp::Start),
            (CoreStatus::Starting, CoreOp::Reload),
            (CoreStatus::Stopping, CoreOp::Start),
            (CoreStatus::Stopping, CoreOp::Reload),
            (CoreStatus::Running, CoreOp::Start),
        ];

        for (status, op) in cases {
            assert!(
                !is_op_allowed(status, op),
                "{status:?} should reject {op:?}"
            );
        }

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        let before = core.state().clone();
        let err = core
            .reload(&paths_in(&temp_root("reload"), PathBuf::from("/nope")))
            .expect_err("reload");
        assert_eq!(err.code().as_str(), "core.invalid_state");
        assert_eq!(core.state(), &before);

        core.begin_start().unwrap();
        let before = core.state().clone();
        let err = core
            .start(&paths_in(&temp_root("start"), PathBuf::from("/nope")))
            .expect_err("start while starting");
        assert_eq!(err.code().as_str(), "core.invalid_state");
        assert_eq!(core.state().status, before.status);
    }

    #[test]
    fn allowed_ops_table() {
        assert!(is_op_allowed(CoreStatus::Stopped, CoreOp::Start));
        assert!(is_op_allowed(CoreStatus::Error, CoreOp::Start));
        assert!(is_op_allowed(CoreStatus::Running, CoreOp::Stop));
        assert!(is_op_allowed(CoreStatus::Running, CoreOp::Reload));
        assert!(is_op_allowed(CoreStatus::Starting, CoreOp::Stop));
        assert!(is_op_allowed(CoreStatus::Stopped, CoreOp::Stop));
        assert!(is_op_allowed(CoreStatus::Error, CoreOp::Stop));
        assert!(is_op_allowed(CoreStatus::Stopping, CoreOp::Stop));
    }

    #[test]
    fn stop_during_starting_allowed() {
        let dir = temp_root("stop-starting");
        let paths = paths_in(&dir, PathBuf::from("/unused"));
        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.begin_start().expect("begin");
        assert_eq!(core.state().status, CoreStatus::Starting);
        core.stop(&paths.pid_file).expect("stop while starting");
        assert_eq!(core.state().status, CoreStatus::Stopped);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopped_start_enters_starting() {
        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        assert_eq!(core.state().status, CoreStatus::Stopped);
        core.begin_start().expect("begin");
        assert_eq!(core.state().status, CoreStatus::Starting);
    }

    #[test]
    fn healthcheck_timeout_kills_child_and_errors() {
        let dir = temp_root("hc-fail");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, b"{}").unwrap();

        let spawner = MockSpawner::with_start_pid(7777);
        let killed = spawner.killed_pids.clone();
        let mut core = mock_ctrl(spawner, FailingHealthProbe, MockReloader::default());

        let err = core.start(&paths).expect_err("health");
        assert_eq!(err.code().as_str(), "core.healthcheck_failed");
        assert_eq!(core.state().status, CoreStatus::Error);
        assert!(
            !killed.lock().unwrap().is_empty(),
            "expected mock child to be killed after healthcheck failure"
        );
        assert!(
            read_pid(&paths.pid_file).unwrap().is_none() || !paths.pid_file.exists(),
            "pid file must be cleared"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Succeeds immediately and records the timeout each probe was given.
    #[derive(Clone, Default)]
    struct TimeoutRecordingProbe {
        timeouts: Arc<std::sync::Mutex<Vec<Duration>>>,
    }

    impl HealthProbe for TimeoutRecordingProbe {
        fn wait_ready(&self, _: &HealthEndpoints, timeout: Duration) -> Result<(), CoreError> {
            self.timeouts.lock().unwrap().push(timeout);
            Ok(())
        }
    }

    #[test]
    fn spawn_probe_uses_spawn_timeout_and_hot_reload_keeps_health_timeout() {
        let dir = temp_root("hc-spawn-timeout");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, b"{}").unwrap();

        let probe = TimeoutRecordingProbe::default();
        let timeouts = probe.timeouts.clone();
        let mut core = mock_ctrl(
            MockSpawner::with_start_pid(4242),
            probe,
            MockReloader::new(MockReloadMode::Ok),
        )
        .with_spawn_health_timeout(Duration::from_millis(900));

        core.start(&paths).expect("start");
        assert_eq!(
            core.reload(&paths).expect("reload"),
            ReloadOutcome::HotReloaded
        );
        assert_eq!(
            *timeouts.lock().unwrap(),
            vec![Duration::from_millis(900), Duration::from_millis(50)],
            "fresh spawn must use the spawn ceiling; hot reload keeps health_timeout"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_controller_uses_longer_spawn_timeout() {
        let core = CoreController::new();
        assert_eq!(core.health_timeout, HEALTHCHECK_TIMEOUT);
        assert_eq!(core.spawn_health_timeout, SPAWN_HEALTHCHECK_TIMEOUT);
        assert!(SPAWN_HEALTHCHECK_TIMEOUT > HEALTHCHECK_TIMEOUT);
    }

    #[test]
    fn reap_exited_child_sets_error_status() {
        let dir = temp_root("reap");
        let pid_file = dir.join("sing-box.pid");
        fs::write(&pid_file, b"1").unwrap();

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.inject_exited_child_for_test();
        assert!(core.reap_exited_child(&pid_file));
        assert_eq!(core.state().status, CoreStatus::Error);
        assert_eq!(
            core.state().message.as_ref().map(|m| m.key.as_str()),
            Some("core.exitedUnexpectedly")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_is_idempotent() {
        let dir = temp_root("stop");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, b"{}").unwrap();

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.start(&paths).expect("start");
        assert_eq!(core.state().status, CoreStatus::Running);

        core.stop(&paths.pid_file).expect("stop1");
        assert_eq!(core.state().status, CoreStatus::Stopped);
        assert!(core.state().inbound_host.is_none());
        assert!(core.state().inbound_port.is_none());

        core.stop(&paths.pid_file).expect("stop2");
        assert_eq!(core.state().status, CoreStatus::Stopped);
        assert!(core.state().inbound_host.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_while_stopping_is_ok() {
        let dir = temp_root("stop-stopping");
        let paths = paths_in(&dir, PathBuf::from("/unused"));
        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.state.status = CoreStatus::Stopping;
        core.stop(&paths.pid_file).expect("stop while stopping");
        core.stop(&paths.pid_file)
            .expect("stop while stopping again");
        assert_eq!(core.state().status, CoreStatus::Stopping);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn stop_of_foreign_pid_fails_and_keeps_pid_file() {
        // PID 1 (launchd/init) is a live root-owned process; a non-root
        // process cannot signal it. stop must fail and must NOT clear the
        // pid file or report Stopped while the process may still run.
        // SAFETY: `geteuid` has no arguments and no failure mode.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = temp_root("stop-foreign");
        let paths = paths_in(&dir, PathBuf::from("/unused"));
        fs::write(&paths.pid_file, b"1").unwrap();

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.begin_start().expect("begin");
        core.child = Some(Box::new(PidProcess::new(1)));
        core.state.status = CoreStatus::Running;

        let err = core.stop(&paths.pid_file).expect_err("EPERM stop");
        assert!(
            err.to_string().contains("request_terminate"),
            "the stop must surface the signal failure: {err}"
        );
        assert_ne!(core.state().status, CoreStatus::Stopped);
        assert_eq!(
            core.state().message.as_ref().map(|m| m.key.as_str()),
            Some("core.stopFailed"),
            "the controller must not claim the foreign process was stopped"
        );
        assert!(
            core.state()
                .message
                .as_ref()
                .unwrap()
                .params
                .get("error")
                .is_some_and(|e| e.contains("request_terminate")),
            "stop failure detail must be retained"
        );
        assert_eq!(
            read_pid(&paths.pid_file).unwrap(),
            Some(1),
            "the pid file must be kept while the foreign process may still run"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn reload_restart_of_foreign_pid_never_spawns_second_core() {
        // The adopted root-owned core cannot be SIGHUP'd (EPERM) and cannot
        // be killed; the reload fallback must fail instead of spawning a
        // second sing-box while the original still runs.
        // SAFETY: `geteuid` has no arguments and no failure mode.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = temp_root("reload-foreign");
        let paths = paths_in(&dir, PathBuf::from("/unused"));
        fs::write(&paths.pid_file, b"1").unwrap();
        fs::write(&paths.config, b"{}").unwrap();

        let spawner = MockSpawner::default();
        let mut core = mock_ctrl(
            spawner,
            ImmediateHealthProbe,
            MockReloader::new(MockReloadMode::Http5xx),
        );
        core.begin_start().expect("begin");
        core.child = Some(Box::new(PidProcess::new(1)));
        core.state.status = CoreStatus::Running;

        let err = core.reload(&paths).expect_err("SIGHUP + kill EPERM");
        assert!(
            err.to_string().contains("stop failed")
                || err.to_string().contains("request_terminate"),
            "the restart must fail on the un-killable foreign pid: {err}"
        );
        assert_eq!(
            read_pid(&paths.pid_file).unwrap(),
            Some(1),
            "no second core may be spawned (a new pid would replace this file) while the original still runs"
        );
        assert_eq!(core.state().status, CoreStatus::Error);
        assert!(
            core.child.is_some(),
            "failed stop must retain the child handle"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_binary_no_pid_file() {
        let dir = temp_root("nobin");
        let paths = paths_in(&dir, dir.join("missing-binary"));
        fs::write(&paths.config, b"{}").unwrap();

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        let err = core.start(&paths).expect_err("missing");
        assert_eq!(err.code().as_str(), "core.not_found");
        assert!(!paths.pid_file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_rejects_when_mixed_port_already_in_use() {
        let dir = temp_root("port-busy");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, b"{}").unwrap();
        let listener = std::net::TcpListener::bind(format!("127.0.0.1:{}", paths.inbound_port))
            .expect("occupy mixed port");

        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        let err = core.start(&paths).expect_err("port busy");
        assert_eq!(err.code().as_str(), "core.spawn_failed");
        assert!(
            err.to_string().contains("already in use"),
            "message should mention port conflict: {err}"
        );
        drop(listener);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pid_written_on_start_cleared_on_stop() {
        let dir = temp_root("pid");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, b"{}").unwrap();

        let mut core = mock_ctrl(
            MockSpawner::with_start_pid(9999),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        core.start(&paths).expect("start");
        assert_eq!(read_pid(&paths.pid_file).unwrap(), Some(9999));

        core.stop(&paths.pid_file).expect("stop");
        assert!(read_pid(&paths.pid_file).unwrap().is_none() || !paths.pid_file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reclaim_command_match_requires_own_config_argument() {
        let unix = "/opt/ice-box/sing-box run -c /tmp/ice-box/config.json";
        assert!(is_reclaimable_core_command(
            unix,
            "/tmp/ice-box/config.json"
        ));
        assert!(
            !is_reclaimable_core_command(unix, "/tmp/ice-box/config.json.bak"),
            "embedded suffix must not match"
        );
        let quoted = r#""C:\Program Files\ice-box\sing-box.exe" run -c "C:\Users\me\AppData\Roaming\ice-box\config.json""#;
        assert!(is_reclaimable_core_command(
            quoted,
            r"C:\Users\me\AppData\Roaming\ice-box\config.json"
        ));
        assert!(
            !is_reclaimable_core_command(
                "/tmp/not-sing-box run -c /tmp/ice-box/config.json",
                "/tmp/ice-box/config.json"
            ),
            "basename must be exactly sing-box"
        );
        assert!(
            !is_reclaimable_core_command(
                "/bin/sh -c sleep /tmp/sing-box run -c /tmp/ice-box/config.json",
                "/tmp/ice-box/config.json"
            ),
            "a shell whose argv mentions sing-box is not the core"
        );
        assert!(
            is_reclaimable_core_command(
                "/bin/sh /tmp/ice-box/sing-box run -c /tmp/ice-box/config.json",
                "/tmp/ice-box/config.json"
            ),
            "a shebang wrapper named sing-box is the leftover core"
        );
    }

    #[test]
    fn image_basename_is_singbox_requires_exact_file_name() {
        assert!(image_basename_is_singbox(
            "/opt/ice-box/sing-box run -c /tmp/c.json"
        ));
        assert!(image_basename_is_singbox(
            r#""C:\Program Files\ice-box\sing-box.exe" run -c x"#
        ));
        assert!(!image_basename_is_singbox("/opt/ice-box/not-sing-box"));
        assert!(!image_basename_is_singbox("/opt/ice-box/sing-box-wrapper"));
    }

    #[test]
    fn adopt_rejects_empty_candidates_and_basename_only_matches() {
        assert!(!process_image_matches_any(
            std::process::id(),
            &[Path::new("/nope/sing-box")]
        ));
        assert!(!process_image_string_matches_core(
            "/tmp/evil/sing-box",
            Path::new("/Library/PrivilegedHelperTools/com.yilong-musk.icebox/sing-box")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn reclaim_orphan_cores_with_config_kills_matching_user_owned_process() {
        let dir = temp_root("scan-reclaim");
        let config = dir.join("config.json");
        fs::write(&config, b"{}").unwrap();
        // A leftover core whose *image* is named sing-box and whose argv is
        // `run -c <config>` — not a shell whose command line merely mentions
        // those tokens. Linux `ps` shows the shebang interpreter plus the
        // script path; `image_basename_is_singbox` accepts that shape.
        let bin = dir.join("sing-box");
        fs::write(&bin, b"#!/bin/sh\nwhile :; do sleep 1; done\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = fs::metadata(&bin).unwrap().permissions();
            perm.set_mode(0o755);
            fs::set_permissions(&bin, perm).unwrap();
        }
        std::thread::sleep(Duration::from_millis(25));
        let mut child = std::process::Command::new(&bin)
            .args(["run", "-c", &config.to_string_lossy()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn fake core");
        let pid = child.id();
        // Give `ps` a moment to see the process.
        std::thread::sleep(Duration::from_millis(200));
        let reclaimed = reclaim_orphan_cores_with_config(&config);
        assert_eq!(
            reclaimed, 1,
            "the user-owned core running our config must be reclaimed"
        );
        // Reap the terminated process (a zombie still answers `kill(pid, 0)`)
        // and confirm it is really gone afterwards.
        let _ = child.wait();
        // SAFETY: `kill(pid, 0)` only probes for existence; the test owns this pid.
        let alive = unsafe { libc::kill(pid as i32, 0) };
        assert!(
            alive != 0,
            "pid {pid} must be terminated after the scan reclaim"
        );
        // A second scan must be a no-op (nothing left).
        assert_eq!(reclaim_orphan_cores_with_config(&config), 0);
        let _ = child.wait();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_singbox_spawn_if_present() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo = manifest.join("../..");
        let third = repo.join("third_party/sing-box");
        let Ok(binary) = resolve_singbox_binary(&third, None) else {
            eprintln!("skip: no sing-box binary under {}", third.display());
            return;
        };

        let dir = temp_root("real");
        // Pick free ports so a locally running instance or other tests cannot
        // occupy them and make this test fail.
        let inbound_port = free_loopback_port();
        let mut clash_api_port = free_loopback_port();
        while clash_api_port == inbound_port {
            clash_api_port = free_loopback_port();
        }
        let mut cfg: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(repo.join("configs/examples/minimal-direct.json")).unwrap(),
        )
        .unwrap();
        cfg["inbounds"][0]["listen_port"] = serde_json::json!(inbound_port);
        cfg["experimental"]["clash_api"]["external_controller"] =
            serde_json::json!(format!("127.0.0.1:{clash_api_port}"));
        let config = dir.join("config.json");
        fs::write(&config, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
        fs::create_dir_all(dir.join("logs")).unwrap();

        let paths = CorePaths {
            binary,
            extra_binaries: Vec::new(),
            config,
            log_file: dir.join("logs/sing-box.log"),
            pid_file: dir.join("sing-box.pid"),
            inbound_host: "127.0.0.1".into(),
            inbound_port,
            clash_api_host: "127.0.0.1".into(),
            clash_api_port,
            clash_api_secret: ice_types::EXAMPLE_CLASH_API_SECRET.to_string(),
            allow_lan: false,
        };

        let mut core = CoreController::new();
        core.start(&paths).expect("real start");
        assert_eq!(core.state().status, CoreStatus::Running);
        assert!(paths.pid_file.exists());
        assert!(paths.log_file.exists());

        core.stop(&paths.pid_file).expect("real stop");
        assert_eq!(core.state().status, CoreStatus::Stopped);
        assert!(core.state().inbound_port.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_2xx_keeps_process_running() {
        let dir = temp_root("g3-hot");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, br#"{"ok":true}"#).unwrap();

        let spawner = MockSpawner::with_start_pid(100);
        let killed = spawner.killed_pids.clone();
        let reloader = MockReloader::new(MockReloadMode::Ok);
        let mut core = mock_ctrl(spawner, ImmediateHealthProbe, reloader.clone());

        core.start(&paths).expect("start");
        let pid_before = read_pid(&paths.pid_file).unwrap();
        assert_eq!(core.state().status, CoreStatus::Running);

        let outcome = core.reload(&paths).expect("reload");
        assert_eq!(outcome, ReloadOutcome::HotReloaded);
        assert_eq!(core.state().status, CoreStatus::Running);
        assert_eq!(reloader.call_count(), 1);
        assert!(
            killed.lock().unwrap().is_empty(),
            "hot reload must not kill process: {:?}",
            killed.lock().unwrap()
        );
        assert_eq!(read_pid(&paths.pid_file).unwrap(), pid_before);
        assert!(!core.needs_proxy_restore());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_5xx_restarts_without_proxy_restore_flag() {
        let dir = temp_root("g3-5xx");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, br#"{"ok":true}"#).unwrap();

        let spawner = MockSpawner::with_start_pid(200);
        let killed = spawner.killed_pids.clone();
        let mut core = mock_ctrl(
            spawner,
            ImmediateHealthProbe,
            MockReloader::new(MockReloadMode::Http5xx),
        );

        core.start(&paths).expect("start");
        assert_eq!(read_pid(&paths.pid_file).unwrap(), Some(200));

        let outcome = core.reload(&paths).expect("restart ok");
        assert_eq!(outcome, ReloadOutcome::Restarted);
        assert_eq!(core.state().status, CoreStatus::Running);
        assert!(
            killed.lock().unwrap().contains(&200),
            "old pid must be stopped"
        );
        assert_eq!(read_pid(&paths.pid_file).unwrap(), Some(201));
        assert!(!core.needs_proxy_restore());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_timeout_same_restart_fallback() {
        let dir = temp_root("g3-timeout");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, br#"{"ok":true}"#).unwrap();

        let mut core = mock_ctrl(
            MockSpawner::with_start_pid(300),
            ImmediateHealthProbe,
            MockReloader::new(MockReloadMode::Timeout),
        );
        core.start(&paths).expect("start");
        let outcome = core.reload(&paths).expect("restart");
        assert_eq!(outcome, ReloadOutcome::Restarted);
        assert_eq!(core.state().status, CoreStatus::Running);
        assert!(!core.needs_proxy_restore());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_and_restart_health_fail_sets_needs_proxy_restore() {
        let dir = temp_root("g3-fail");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, br#"{"ok":true}"#).unwrap();

        let health = SequenceHealthProbe::new(vec![
            Ok(()), // start
            Err(CoreError::HealthcheckFailed("restart probe fail".into())),
        ]);
        let mut core = mock_ctrl(
            MockSpawner::with_start_pid(400),
            health,
            MockReloader::new(MockReloadMode::Http5xx),
        );
        core.start(&paths).expect("start");

        let err = core.reload(&paths).expect_err("should fail");
        assert_eq!(err.code().as_str(), "core.healthcheck_failed");
        assert_eq!(core.state().status, CoreStatus::Error);
        assert!(
            core.needs_proxy_restore(),
            "shell must restore proxy after failed restart"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_tcp_ok_http_fail_takes_restart_path() {
        let dir = temp_root("g3-http-fail");
        let bin = marker_binary(&dir);
        let paths = paths_in(&dir, bin);
        fs::write(&paths.config, br#"{"ok":true}"#).unwrap();

        let health = SequenceHealthProbe::new(vec![
            Ok(()), // start TCP
            Ok(()), // reload TCP
            Ok(()), // restart TCP
        ])
        .with_http(vec![
            Ok(()), // start HTTP
            Err(CoreError::HealthcheckFailed("http probe fail".into())),
            Ok(()), // restart HTTP
        ]);
        let spawner = MockSpawner::with_start_pid(700);
        let killed = spawner.killed_pids.clone();
        let mut core = mock_ctrl(spawner, health, MockReloader::new(MockReloadMode::Ok));
        core.start(&paths).expect("start");

        let outcome = core.reload(&paths).expect("restart after http fail");
        assert_eq!(outcome, ReloadOutcome::Restarted);
        assert!(killed.lock().unwrap().contains(&700));
        assert_eq!(core.state().status, CoreStatus::Running);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopped_reload_invalid_state() {
        let mut core = mock_ctrl(
            MockSpawner::default(),
            ImmediateHealthProbe,
            MockReloader::default(),
        );
        let before = core.state().clone();
        let err = core
            .reload(&paths_in(&temp_root("g3-stop"), PathBuf::from("/x")))
            .expect_err("invalid");
        assert_eq!(err.code().as_str(), "core.invalid_state");
        assert_eq!(core.state(), &before);
    }

    #[test]
    fn real_singbox_hot_reload_if_present() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo = manifest.join("../..");
        let third = repo.join("third_party/sing-box");
        let Ok(binary) = resolve_singbox_binary(&third, None) else {
            eprintln!("skip: no sing-box binary under {}", third.display());
            return;
        };

        let dir = temp_root("g3-real");
        let inbound_port = free_loopback_port();
        let mut clash_api_port = free_loopback_port();
        while clash_api_port == inbound_port {
            clash_api_port = free_loopback_port();
        }
        let mut cfg: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(repo.join("configs/examples/minimal-direct.json")).unwrap(),
        )
        .unwrap();
        cfg["inbounds"][0]["listen_port"] = serde_json::json!(inbound_port);
        cfg["experimental"]["clash_api"]["external_controller"] =
            serde_json::json!(format!("127.0.0.1:{clash_api_port}"));
        let config = dir.join("config.json");
        fs::write(&config, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
        fs::create_dir_all(dir.join("logs")).unwrap();

        let paths = CorePaths {
            binary,
            extra_binaries: Vec::new(),
            config: config.clone(),
            log_file: dir.join("logs/sing-box.log"),
            pid_file: dir.join("sing-box.pid"),
            inbound_host: "127.0.0.1".into(),
            inbound_port,
            clash_api_host: "127.0.0.1".into(),
            clash_api_port,
            clash_api_secret: ice_types::EXAMPLE_CLASH_API_SECRET.to_string(),
            allow_lan: false,
        };

        let mut core = CoreController::new();
        core.start(&paths).expect("start");
        #[cfg(unix)]
        let pid_before = read_pid(&paths.pid_file).unwrap();

        cfg["log"]["level"] = serde_json::json!("debug");
        fs::write(&config, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let outcome = core.reload(&paths).expect("reload");
        assert_eq!(core.state().status, CoreStatus::Running);
        // SIGHUP keeps the process (Unix); Windows has no in-process reload and the
        // controller restarts the process from config.json.
        #[cfg(unix)]
        assert_eq!(outcome, ReloadOutcome::HotReloaded);
        #[cfg(unix)]
        assert_eq!(read_pid(&paths.pid_file).unwrap(), pid_before);
        #[cfg(windows)]
        assert_eq!(outcome, ReloadOutcome::Restarted);

        // Clash API should still answer. After SIGHUP the HTTP listener can briefly
        // drop in-flight connections while sing-box rebuilds it, so retry until the
        // controller actually serves (TCP connect alone is not enough).
        let url = format!("http://127.0.0.1:{}/configs", paths.clash_api_port);
        let auth = format!("Bearer {}", paths.clash_api_secret);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let body = loop {
            match ureq::get(&url).set("Authorization", &auth).call() {
                Ok(resp) => match resp.into_string() {
                    Ok(body) => break body,
                    Err(e) => {
                        if std::time::Instant::now() >= deadline {
                            panic!("clash API not ready after reload: {e}");
                        }
                    }
                },
                Err(e) => {
                    if std::time::Instant::now() >= deadline {
                        panic!("clash API not ready after reload: {e}");
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(body.contains("log-level"), "configs body: {body}");

        core.stop(&paths.pid_file).expect("stop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mock_spawner_increments_pid() {
        let s = MockSpawner::with_start_pid(1);
        assert_eq!(s.next_pid.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn strip_ansi_light_preserves_utf8() {
        let raw = "\u{1b}[31m致命错误\u{1b}[0m bind: address already in use";
        assert_eq!(
            strip_ansi_light(raw),
            "致命错误 bind: address already in use"
        );
    }

    #[test]
    fn skip_partial_utf8_prefix_drops_leading_continuations() {
        // UTF-8 for "中" is E4 B8 AD; start mid-character with B8 AD + rest.
        let full = "中国".as_bytes();
        let mid = &full[1..];
        let skipped = skip_partial_utf8_prefix(mid);
        assert_eq!(std::str::from_utf8(skipped).unwrap(), "国");
    }

    #[test]
    fn ensure_ports_skips_wildcard_when_allow_lan_off() {
        // Hold the mixed port on another loopback alias so 127.0.0.1:port stays free.
        // On Linux this also blocks binding 0.0.0.0:port; Windows often still allows
        // the wildcard bind (different exclusivity), so the allow_lan=true assertion
        // is gated on an actual failed wildcard probe.
        let Ok(holder) = std::net::TcpListener::bind("127.0.0.2:0") else {
            eprintln!("skip: 127.0.0.2 bind unavailable on this host");
            return;
        };
        let port = holder.local_addr().unwrap().port();
        let mut clash_port = free_loopback_port();
        while clash_port == port {
            clash_port = free_loopback_port();
        }
        let dir = temp_root("ports-lan");
        let paths = CorePaths {
            binary: dir.join("x"),
            extra_binaries: Vec::new(),
            config: dir.join("c.json"),
            log_file: dir.join("l.log"),
            pid_file: dir.join("p.pid"),
            inbound_host: "127.0.0.1".into(),
            inbound_port: port,
            clash_api_host: "127.0.0.1".into(),
            clash_api_port: clash_port,
            clash_api_secret: String::new(),
            allow_lan: false,
        };
        ensure_listen_ports_free(&paths).expect("loopback-only probe must succeed");

        if tcp_bind_available("0.0.0.0", port) {
            eprintln!(
                "skip allow_lan=true assertion: platform allows 0.0.0.0 bind alongside 127.0.0.2"
            );
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        let lan = CorePaths {
            allow_lan: true,
            ..paths
        };
        let err = ensure_listen_ports_free(&lan).expect_err("wildcard probe must fail");
        assert!(
            err.to_string().contains("0.0.0.0"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
