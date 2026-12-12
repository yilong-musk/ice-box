// SPDX-License-Identifier: GPL-3.0-or-later

//! TUN capture runtime controller (`docs/tun.md`).
//!
//! `CaptureController` owns the active backend and the state machine; no path
//! infers the backend from `tun.enabled` or a backup file. `RecoveryRequired`
//! is fail-closed: both backends stay disabled until recovery succeeds.

use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ice_config::{
    save_settings_for, write_json_atomic, AppError, AppPaths, AppSettings, CaptureIntent,
    ErrorCode, TunSettings, UiMessage,
};
use ice_core::{CoreHandle, CoreStatus, ListenOwner};
use ice_engine::{host_platform, ProfileCache};
use ice_proxy_sys::{proxy_backup_indicates_ownership, SystemProxy};
use ice_tun_sys::{
    create_backend, steps, AppliedTun, JournalState, RecoveryDriver, RecoveryOutcome, TunBackend,
    TunCapability, TunConfig, TunError, TunJournal, TunStack,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::lock_poisoned;
use crate::orchestrate::{
    build_core_paths, build_core_paths_best_effort, generate_config_with_dot,
    orchestrate_disable_system_proxy, orchestrate_enable_system_proxy,
};

fn map_tun(err: TunError) -> AppError {
    err.into()
}

/// Bounded wait for the app's own Clash API connections to release the core
/// ports. The `/traffic` stream lingers in `CLOSE_WAIT`, which macOS counts as a
/// holder, so the next bind would fail with `EADDRINUSE`; the probe uses
/// `SO_REUSEADDR` like the core, so only a live holder blocks it.
fn wait_for_core_ports_released(settings: &AppSettings) -> bool {
    // 7 * 300 ms = 2.1 s: the 1.5 s monitor read-loop bound + 0.6 s margin.
    const RELEASE_WAIT_TRIES: u32 = 7;
    const RELEASE_WAIT_DELAY_MS: u64 = 300;
    let mixed_host = if settings.allow_lan {
        "0.0.0.0"
    } else {
        settings.mixed_listen.as_str()
    };
    let probes: [(&str, u16); 2] = [
        (mixed_host, settings.mixed_port),
        (settings.clash_api_listen.as_str(), settings.clash_api_port),
    ];
    for _ in 0..RELEASE_WAIT_TRIES {
        if probes
            .iter()
            .all(|(host, port)| ice_core::tcp_bind_available(host, *port))
        {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(RELEASE_WAIT_DELAY_MS));
    }
    tracing::warn!(
        "core ports not bindable after {} ms; the next core start may fail with bind: address already in use",
        u64::from(RELEASE_WAIT_TRIES) * RELEASE_WAIT_DELAY_MS
    );
    false
}

const PORT_RELEASE_POLL: Duration = Duration::from_millis(200);
/// No process is listening, but the wildcard bind still fails after the
/// elevated core's connections close. macOS holds that port until
/// `net.inet.tcp.fin_timeout` (60s). The wait ends as soon as the bind works.
const UNOWNED_PORT_WAIT: Duration = Duration::from_secs(60);
/// After this install's listener is signaled, or the helper is asked to stop
/// a root-owned one. The helper's own stop already waits out its reap.
const OWN_LISTENER_WAIT: Duration = Duration::from_secs(2);

struct PortTarget {
    kind: &'static str,
    host: String,
    port: u16,
}

struct PortReleaseBudget {
    poll: Duration,
    unowned: Duration,
    own: Duration,
}

trait PortOps {
    fn bindable(&mut self, host: &str, port: u16) -> bool;
    fn owners_of(&mut self, port: u16) -> Vec<ListenOwner>;
    fn stop(&mut self, pid: u32, image: &str) -> io::Result<()>;
    fn stop_elevated(&mut self) -> Result<(), AppError>;
}

struct LivePorts<E> {
    stop_elevated: E,
}

impl<E> PortOps for LivePorts<E>
where
    E: FnMut() -> Result<(), AppError>,
{
    fn bindable(&mut self, host: &str, port: u16) -> bool {
        ice_core::tcp_bind_available(host, port)
    }

    fn owners_of(&mut self, port: u16) -> Vec<ListenOwner> {
        ice_core::tcp_listen_owners(port)
    }

    fn stop(&mut self, pid: u32, image: &str) -> io::Result<()> {
        ice_core::stop_listen_owner(pid, image)
    }

    fn stop_elevated(&mut self) -> Result<(), AppError> {
        (self.stop_elevated)()
    }
}

/// Make the mixed and Clash API ports bindable before a diagnostic restart.
///
/// A listener whose image is this install's sing-box is stopped. Any other
/// program fails the restart with its name and pid. A port with no listener
/// is retried until it can be bound. The caller must not start the core when
/// this returns an error.
fn release_core_ports_for_restart(
    settings: &AppSettings,
    own_bins: &[PathBuf],
    stop_elevated: impl FnMut() -> Result<(), AppError>,
) -> Result<(), AppError> {
    release_blocked_ports(
        &port_targets(settings),
        own_bins,
        &mut LivePorts { stop_elevated },
        PortReleaseBudget {
            poll: PORT_RELEASE_POLL,
            unowned: UNOWNED_PORT_WAIT,
            own: OWN_LISTENER_WAIT,
        },
    )
}

fn port_targets(settings: &AppSettings) -> [PortTarget; 2] {
    let mixed_host = if settings.allow_lan {
        "0.0.0.0".to_string()
    } else {
        settings.mixed_listen.clone()
    };
    [
        PortTarget {
            kind: "mixed",
            host: mixed_host,
            port: settings.mixed_port,
        },
        PortTarget {
            kind: "clash API",
            host: settings.clash_api_listen.clone(),
            port: settings.clash_api_port,
        },
    ]
}

fn image_is_ours(image: &str, own_bins: &[PathBuf]) -> bool {
    let image_path = Path::new(image);
    if !image_path.is_absolute() {
        return false;
    }
    let Ok(image_real) = image_path.canonicalize() else {
        return false;
    };
    own_bins.iter().any(|bin| {
        bin.canonicalize()
            .ok()
            .is_some_and(|real| real == image_real)
    })
}

fn owner_name(image: &str) -> &str {
    Path::new(image)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(image)
}

fn port_conflict(target: &PortTarget, owner: &ListenOwner, still: bool) -> AppError {
    let state = if still {
        "is still in use"
    } else {
        "is in use"
    };
    AppError::new(
        ErrorCode::CoreSpawnFailed,
        format!(
            "{} port {}:{} {state} by {} (pid {})",
            target.kind,
            target.host,
            target.port,
            owner_name(&owner.image),
            owner.pid
        ),
    )
}

fn release_blocked_ports(
    targets: &[PortTarget],
    own_bins: &[PathBuf],
    ops: &mut impl PortOps,
    budget: PortReleaseBudget,
) -> Result<(), AppError> {
    let mut settle_until: Option<Instant> = None;
    let mut elevated_requested = false;
    let mut unowned_since: Option<Instant> = None;
    let mut logged_unowned = false;

    loop {
        let blocked: Vec<&PortTarget> = targets
            .iter()
            .filter(|target| !ops.bindable(&target.host, target.port))
            .collect();
        if blocked.is_empty() {
            return Ok(());
        }

        let mut rows: Vec<(usize, ListenOwner)> = Vec::new();
        for (index, target) in blocked.iter().enumerate() {
            for owner in ops.owners_of(target.port) {
                if owner.pid == 0 {
                    continue;
                }
                if rows.iter().any(|(_, existing)| existing.pid == owner.pid) {
                    continue;
                }
                rows.push((index, owner));
            }
        }

        if let Some((index, owner)) = rows
            .iter()
            .find(|(_, owner)| !image_is_ours(&owner.image, own_bins))
        {
            return Err(port_conflict(blocked[*index], owner, false));
        }

        if rows.is_empty() {
            settle_until = None;
            if !logged_unowned {
                tracing::info!(
                    port = blocked[0].port,
                    "core port has no listener; waiting for it to become bindable"
                );
                logged_unowned = true;
            }
            let since = unowned_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= budget.unowned {
                let message = format!(
                    "{} port {}:{} could not be bound and no process is listening",
                    blocked[0].kind, blocked[0].host, blocked[0].port
                );
                tracing::warn!("{message}");
                return Err(AppError::new(ErrorCode::CoreSpawnFailed, message));
            }
            std::thread::sleep(budget.poll);
            continue;
        }
        unowned_since = None;

        if let Some(until) = settle_until {
            if Instant::now() >= until {
                let (index, owner) = &rows[0];
                return Err(port_conflict(blocked[*index], owner, true));
            }
            std::thread::sleep(budget.poll);
            continue;
        }

        let mut need_elevated = false;
        for (index, owner) in &rows {
            match ops.stop(owner.pid, &owner.image) {
                Ok(()) => {
                    tracing::info!(
                        pid = owner.pid,
                        port = blocked[*index].port,
                        "stopped leftover sing-box listener"
                    );
                }
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    need_elevated = true;
                }
                Err(err) => {
                    return Err(AppError::new(
                        ErrorCode::CoreSpawnFailed,
                        format!(
                            "{} port {}:{} is in use by {} (pid {}): {err}",
                            blocked[*index].kind,
                            blocked[*index].host,
                            blocked[*index].port,
                            owner_name(&owner.image),
                            owner.pid
                        ),
                    ));
                }
            }
        }
        if need_elevated && !elevated_requested {
            tracing::info!("stopping root-owned sing-box listener through the privileged helper");
            ops.stop_elevated()?;
            elevated_requested = true;
        }
        settle_until = Some(Instant::now() + budget.own);
    }
}

/// The backend that currently captures traffic (`docs/tun.md` status payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrafficCapture {
    /// No capture backend is claimed (core may still run for diagnostics).
    Inactive,
    /// The OS HTTP/HTTPS/SOCKS proxy is applied.
    SystemProxy,
    /// TUN capture is active.
    Tun,
}

/// TUN capture lifecycle (`docs/tun.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunStatus {
    Disabled,
    Preparing,
    Enabled,
    Stopping,
    PermissionRequired,
    Error,
    RecoveryRequired,
}

/// Status payload fragment (`docs/tun.md`). `traffic_capture` is derived only
/// from the controller; `configured_tun` is the committed settings desire.
#[derive(Debug, Clone, Serialize)]
pub struct CaptureStatus {
    pub traffic_capture: TrafficCapture,
    pub configured_tun: bool,
    pub tun_status: TunStatus,
    pub tun_interface: Option<String>,
    pub tun_error: Option<AppError>,
    pub capture_transition_id: Option<String>,
    pub tun_available: bool,
    pub tun_unavailable_reason: Option<UiMessage>,
    /// Derived from the backend capability, not a bare `cfg!`, so the controls
    /// reappear once the capability turns supported.
    pub tun_ui_hidden: bool,
}

/// Interrupted settings-transaction record (`docs/tun.md`). `settings.json` is
/// never touched until the transition succeeds, so a leftover record on
/// startup simply means "the committed settings are still the old state".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSettingsRecord {
    pub candidate: AppSettings,
    pub created_at: String,
}

struct CaptureInner {
    active: TrafficCapture,
    tun_status: TunStatus,
    transition_id: Option<String>,
    tun_interface: Option<String>,
    tun_error: Option<AppError>,
    /// Probed DoT pair pinned for the currently active TUN session so live
    /// config rewrites never re-probe through active TUN routes.
    active_tun_dot: Option<ice_config::SelectedDot>,
    /// Whether the helper has run the elevated core at least once this app
    /// session; latched, never cleared, so the log view keeps merging the
    /// helper core log after TUN capture stops.
    helper_core_used: bool,
}

impl CaptureInner {
    fn can_refresh_backend(&self) -> bool {
        self.active != TrafficCapture::Tun
            && !matches!(self.tun_status, TunStatus::Preparing | TunStatus::Stopping)
    }
}

pub(crate) struct LiveTransitionOverlay {
    pub tun_status: TunStatus,
    pub capture_transition_id: Option<String>,
}

pub struct CaptureController {
    paths: AppPaths,
    owner: String,
    resource_dir: Option<PathBuf>,
    backend: Mutex<Box<dyn TunBackend + Send>>,
    /// Serializes `refresh_backend()` so concurrent callers cannot overwrite
    /// a freshly created backend with an older one.
    refresh_lock: Mutex<()>,
    /// Cached static capability report. Reads never take the backend lock, so
    /// status polls cannot queue behind a transition (the backend mutex is
    /// held for the whole enable/disable convergence window).
    capability: Mutex<TunCapability>,
    inner: Mutex<CaptureInner>,
    /// Shared with `AppState.profile_parse_cache` so TUN transitions reuse
    /// the parsed profile (SUB-6).
    profile_cache: Arc<ProfileCache>,
    /// Preserves a test-injected fake backend across `refresh_backend()` calls.
    #[cfg(test)]
    injected_backend: bool,
}

/// File name of the per-installation owner token inside the app data dir.
/// Persisted so the token survives data-dir relocations (a path-derived
/// token would invalidate a non-clean journal after a move, stranding it as
/// `ForeignJournal` with no in-app escape).
pub const OWNER_TOKEN_FILE: &str = "installation-id";

fn is_valid_owner_token(token: &str) -> bool {
    token
        .strip_prefix("ice-box:")
        .is_some_and(|hex| hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Stable per-installation owner token: `ice-box:<64-bit hex>`, persisted in
/// the app data dir. Recovery refuses journals from other installations.
///
/// The token is a persisted random id, not a hash of the data-dir path, so
/// moving/renaming the data dir keeps the token stable and a non-clean
/// journal stays recoverable instead of becoming `ForeignJournal`.
pub fn tun_owner_token(paths: &AppPaths) -> String {
    let _ = fs::create_dir_all(paths.root());
    let token_path = paths.root().join(OWNER_TOKEN_FILE);
    if let Ok(existing) = fs::read_to_string(&token_path) {
        if is_valid_owner_token(existing.trim()) {
            return existing.trim().to_string();
        }
    }
    // Migration: a journal written before the token file existed carries the
    // installation's owner token. Adopt it so an outstanding journal is not
    // stranded as foreign by the move to a persisted token.
    if let Ok(Some(journal)) = TunJournal::load(&paths.tun_state()) {
        if is_valid_owner_token(&journal.owner_token) {
            let _ = fs::write(&token_path, format!("{}\n", journal.owner_token));
            return journal.owner_token;
        }
    }
    // Fresh installation: generate and persist a random token. Best effort —
    // a read-only data dir falls back to the path hash so the app still
    // starts (TUN transitions would fail on the journal write anyway).
    let token = format!("ice-box:{:016x}", (Uuid::new_v4().as_u128() >> 64) as u64);
    if fs::write(&token_path, format!("{token}\n")).is_ok() {
        token
    } else {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        paths.root().to_string_lossy().hash(&mut hasher);
        format!("ice-box:{:016x}", hasher.finish())
    }
}

fn tun_config_from_settings(settings: &AppSettings) -> TunConfig {
    let stack = match settings.tun.stack.as_str() {
        "system" => TunStack::System,
        "mixed" => TunStack::Mixed,
        _ => TunStack::Gvisor,
    };
    TunConfig {
        interface_name: settings.tun.interface_name.clone(),
        addresses: vec![
            settings.tun.ipv4_address.clone(),
            settings.tun.ipv6_address.clone(),
        ],
        mtu: settings.tun.mtu,
        stack,
        auto_route: settings.tun.auto_route,
        strict_route: settings.tun.strict_route,
        dns_hijack: settings.tun.dns_hijack,
        hijack_dns_servers: Vec::new(),
    }
}

/// Whether two TUN settings change the capture topology (`docs/tun.md`). The
/// interface name is excluded: it is resolved per transition by the backend.
pub fn tun_topology_changed(a: &TunSettings, b: &TunSettings) -> bool {
    a.ipv4_address != b.ipv4_address
        || a.ipv6_address != b.ipv6_address
        || a.mtu != b.mtu
        || a.stack != b.stack
        || a.dns_hijack != b.dns_hijack
        || a.auto_route != b.auto_route
        || a.strict_route != b.strict_route
}

/// A settings save whose only runtime change is the `tun.enabled` desire.
/// The save path applies that desire transactionally when a capture backend is
/// active, and persists it as the next-start choice when the service is off.
pub fn only_tun_enabled_changed(previous: &AppSettings, next: &AppSettings) -> bool {
    let mut left = previous.clone();
    let mut right = next.clone();
    left.tun.enabled = false;
    right.tun.enabled = false;
    left == right && previous.tun.enabled != next.tun.enabled
}

impl CaptureController {
    pub fn new(paths: AppPaths, resource_dir: Option<PathBuf>) -> Self {
        Self::with_profile_cache(paths, resource_dir, Arc::new(ProfileCache::new()))
    }

    pub fn with_profile_cache(
        paths: AppPaths,
        resource_dir: Option<PathBuf>,
        profile_cache: Arc<ProfileCache>,
    ) -> Self {
        let owner = tun_owner_token(&paths);
        // Resolve the bundled binary at construction so the dev `sudo`
        // runner (`ICE_BOX_TUN_DEV_SUDO`) can spawn the elevated core; the
        // enable path resolves the binary again and surfaces a clean error
        // when it is missing.
        let binary = crate::orchestrate::resolve_binary(resource_dir.as_deref()).ok();
        let mut backend = create_backend(&owner, paths.config(), binary, paths.core_log());
        backend.attach_journal(paths.tun_state());
        let capability = backend.capability();
        Self {
            paths,
            owner,
            resource_dir,
            backend: Mutex::new(backend),
            refresh_lock: Mutex::new(()),
            capability: Mutex::new(capability),
            inner: Mutex::new(CaptureInner {
                active: TrafficCapture::Inactive,
                tun_status: TunStatus::Disabled,
                transition_id: None,
                tun_interface: None,
                tun_error: None,
                active_tun_dot: None,
                helper_core_used: false,
            }),
            profile_cache,
            #[cfg(test)]
            injected_backend: false,
        }
    }

    pub(crate) fn rewrite_config(
        &self,
        settings: &AppSettings,
        intent: CaptureIntent,
    ) -> Result<bool, AppError> {
        self.rewrite_config_with_dot(settings, intent, None)
    }

    pub(crate) fn rewrite_config_with_dot(
        &self,
        settings: &AppSettings,
        intent: CaptureIntent,
        dot: Option<ice_config::SelectedDot>,
    ) -> Result<bool, AppError> {
        generate_config_with_dot(
            &self.paths,
            settings,
            intent,
            Some(self.profile_cache.as_ref()),
            dot,
        )
    }

    #[cfg(test)]
    pub fn with_backend_for_tests(
        paths: AppPaths,
        mut backend: Box<dyn TunBackend + Send>,
    ) -> Self {
        // Host-free controller tests run on every CI host with an injected
        // (fake) backend; the compile-time platform TUN gate in ice-config
        // would otherwise reject Tun config generation on non-macOS runners
        // before the fake is ever exercised.
        ice_config::force_tun_gate_ready();
        let owner = tun_owner_token(&paths);
        backend.attach_journal(paths.tun_state());
        let capability = backend.capability();
        Self {
            paths,
            owner,
            resource_dir: None,
            backend: Mutex::new(backend),
            refresh_lock: Mutex::new(()),
            capability: Mutex::new(capability),
            inner: Mutex::new(CaptureInner {
                active: TrafficCapture::Inactive,
                tun_status: TunStatus::Disabled,
                transition_id: None,
                tun_interface: None,
                tun_error: None,
                active_tun_dot: None,
                helper_core_used: false,
            }),
            profile_cache: Arc::new(ProfileCache::new()),
            injected_backend: true,
        }
    }

    pub fn active_backend(&self) -> TrafficCapture {
        self.inner
            .lock()
            .map(|inner| inner.active)
            .unwrap_or(TrafficCapture::Inactive)
    }

    /// Whether the helper has run the elevated core this app session (latched
    /// on the first helper-managed TUN transition). The log view merges the
    /// helper core log while this holds, so a finished TUN session's core
    /// lines stay visible after capture stops.
    pub fn helper_core_used(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.helper_core_used)
            .unwrap_or(false)
    }

    /// Resource dir handed to backend construction (bundle resources in
    /// production, `None` in tests); used by helper-core drift checks.
    pub fn resource_dir(&self) -> Option<&Path> {
        self.resource_dir.as_deref()
    }

    /// Rebuild the platform backend while TUN is not active and no TUN
    /// transition is in flight. Safe while `SystemProxy`, `Error`,
    /// `PermissionRequired`, or `RecoveryRequired` is active so installing or
    /// repairing the helper / scheduled task immediately takes effect on the
    /// next live switch or recovery retry.
    pub fn refresh_backend(&self) -> Result<(), AppError> {
        #[cfg(test)]
        if self.injected_backend {
            return Ok(());
        }
        let _refresh = self
            .refresh_lock
            .lock()
            .map_err(|_| lock_poisoned("capture refresh"))?;
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            if !inner.can_refresh_backend() {
                return Ok(());
            }
        }
        let binary = crate::orchestrate::resolve_binary(self.resource_dir.as_deref()).ok();
        let mut backend = create_backend(
            &self.owner,
            self.paths.config(),
            binary,
            self.paths.core_log(),
        );
        backend.attach_journal(self.paths.tun_state());
        let capability = backend.capability();
        let mut slot = self
            .backend
            .lock()
            .map_err(|_| lock_poisoned("capture backend"))?;
        {
            let inner = self
                .inner
                .lock()
                .map_err(|_| lock_poisoned("capture state"))?;
            if !inner.can_refresh_backend() {
                return Ok(());
            }
        }
        *slot = backend;
        let mut cached = self
            .capability
            .lock()
            .map_err(|_| lock_poisoned("capture capability"))?;
        *cached = capability;
        Ok(())
    }

    /// Lock-free (never takes `backend`) view of an in-flight TUN transition,
    /// used by `collect_status` when a mutation currently holds `orchestrate`.
    pub(crate) fn live_transition_overlay(&self) -> Option<LiveTransitionOverlay> {
        let inner = self.inner.lock().ok()?;
        if matches!(inner.tun_status, TunStatus::Preparing | TunStatus::Stopping) {
            Some(LiveTransitionOverlay {
                tun_status: inner.tun_status,
                capture_transition_id: inner.transition_id.clone(),
            })
        } else {
            None
        }
    }

    pub fn tun_status(&self) -> TunStatus {
        self.inner
            .lock()
            .map(|inner| inner.tun_status)
            .unwrap_or(TunStatus::Disabled)
    }

    /// The capture intent to use when regenerating config for a normal
    /// (policy-only) apply: TUN while TUN is owned, Diagnostic otherwise.
    pub fn apply_intent(&self) -> CaptureIntent {
        match self.active_backend() {
            TrafficCapture::Tun => CaptureIntent::Tun,
            _ => CaptureIntent::Diagnostic,
        }
    }

    /// The DoT resolver pair pinned for the currently active TUN session, if any.
    pub(crate) fn active_tun_dot(&self) -> Option<ice_config::SelectedDot> {
        let inner = self.inner.lock().ok()?;
        (inner.active == TrafficCapture::Tun).then_some(inner.active_tun_dot)?
    }

    /// Report capture state; never fails (status polls must not error). The
    /// capability is cached at backend (re)build so this never blocks behind
    /// a transition holding the backend mutex.
    pub fn status(&self, settings: &AppSettings) -> CaptureStatus {
        let capability = self
            .capability
            .lock()
            .ok()
            .map(|capability| capability.clone())
            .unwrap_or_else(|| ice_tun_sys::unsupported_capability("controller unavailable"));
        let inner = self.inner.lock().ok().map(|i| {
            (
                i.active,
                i.tun_status,
                i.tun_interface.clone(),
                i.tun_error.clone(),
                i.transition_id.clone(),
            )
        });
        let (traffic_capture, tun_status, tun_interface, tun_error, transition_id) = match inner {
            Some(value) => value,
            None => (
                TrafficCapture::Inactive,
                TunStatus::Disabled,
                None,
                None,
                None,
            ),
        };
        CaptureStatus {
            traffic_capture,
            configured_tun: settings.tun.enabled,
            tun_status,
            tun_interface,
            tun_error,
            capture_transition_id: transition_id,
            tun_available: capability.supported,
            tun_unavailable_reason: capability.reason.map(|r| {
                if r.contains('.') && !r.contains(' ') {
                    UiMessage::new(r)
                } else {
                    UiMessage::raw(r)
                }
            }),
            // Windows and Linux hide TUN controls while the backend is
            // unsupported (e.g. missing bundled binary or unsupported host).
            // Deriving from the backend capability (not a bare platform flag)
            // keeps the two in lockstep: controls reappear automatically once
            // the capability turns supported.
            tun_ui_hidden: cfg!(any(target_os = "windows", target_os = "linux"))
                && !capability.supported,
        }
    }
}

mod journal;
mod recovery;
mod transition;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod port_release {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::slice::from_ref;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    type BindFn = Box<dyn Fn(&str, u16) -> bool>;
    type OwnersFn = Box<dyn Fn(u16) -> Vec<ListenOwner>>;
    type StopFn = Box<dyn Fn(u32, &str) -> io::Result<()>>;
    type ElevatedFn = Box<dyn Fn() -> Result<(), AppError>>;

    use super::*;

    struct Fake {
        bindable: BindFn,
        owners_of: OwnersFn,
        stop: StopFn,
        stop_elevated: ElevatedFn,
    }

    impl PortOps for Fake {
        fn bindable(&mut self, host: &str, port: u16) -> bool {
            (self.bindable)(host, port)
        }

        fn owners_of(&mut self, port: u16) -> Vec<ListenOwner> {
            (self.owners_of)(port)
        }

        fn stop(&mut self, pid: u32, image: &str) -> io::Result<()> {
            (self.stop)(pid, image)
        }

        fn stop_elevated(&mut self) -> Result<(), AppError> {
            (self.stop_elevated)()
        }
    }

    fn count() -> Rc<Cell<i32>> {
        Rc::new(Cell::new(0))
    }

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempBin {
        path: PathBuf,
    }

    impl TempBin {
        fn new() -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("ice-box-listen-owner-{}-{seq}", std::process::id()));
            std::fs::write(&path, b"x").unwrap();
            Self { path }
        }

        fn image(&self) -> String {
            self.path
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        }
    }

    impl Drop for TempBin {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn target(kind: &'static str, host: &str, port: u16) -> PortTarget {
        PortTarget {
            kind,
            host: host.to_string(),
            port,
        }
    }

    fn budget(unowned_ms: u64, own_ms: u64) -> PortReleaseBudget {
        PortReleaseBudget {
            poll: Duration::from_millis(1),
            unowned: Duration::from_millis(unowned_ms),
            own: Duration::from_millis(own_ms),
        }
    }

    #[test]
    fn image_matches_only_the_canonical_path() {
        let bin = TempBin::new();
        let image = bin.image();
        assert!(image_is_ours(&image, from_ref(&bin.path)));
        assert!(!image_is_ours("sing-box", from_ref(&bin.path)));
        assert!(!image_is_ours(&image, &[]));
    }

    #[test]
    fn bindable_ports_skip_the_owner_lookup() {
        let looked = Rc::new(Cell::new(false));
        let looked_in_lookup = Rc::clone(&looked);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| true),
                owners_of: Box::new(move |_port| {
                    looked_in_lookup.set(true);
                    Vec::new()
                }),
                stop: Box::new(|_pid, _image| Ok(())),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        );
        assert!(result.is_ok());
        assert!(!looked.get());
    }

    #[test]
    fn foreign_listener_is_named_and_not_signaled() {
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| {
                    vec![ListenOwner {
                        pid: 77,
                        image: "/no/such/ice-box-holder".to_string(),
                    }]
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.is_code(ErrorCode::CoreSpawnFailed));
        assert!(err.message.contains("ice-box-holder"), "{}", err.message);
        assert!(err.message.contains("77"), "{}", err.message);
        assert!(!err.message.contains("still in use"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn command_name_is_not_treated_as_this_install() {
        let bin = TempBin::new();
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| {
                    vec![ListenOwner {
                        pid: 7,
                        image: "sing-box".to_string(),
                    }]
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.message.contains("sing-box"), "{}", err.message);
        assert!(err.message.contains("(pid 7)"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn own_listener_is_stopped_before_the_port_is_reused() {
        let bin = TempBin::new();
        let image = bin.image();
        let stopped = count();
        let elevated = count();
        let released = Rc::new(Cell::new(false));
        let stopped_in_stop = Rc::clone(&stopped);
        let elevated_in_stop = Rc::clone(&elevated);
        let released_for_bind = Rc::clone(&released);
        let released_for_stop = Rc::clone(&released);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(move |_host, _port| released_for_bind.get()),
                owners_of: Box::new({
                    let image = image.clone();
                    move |_port| {
                        vec![ListenOwner {
                            pid: 4248,
                            image: image.clone(),
                        }]
                    }
                }),
                stop: Box::new({
                    let image = image.clone();
                    move |pid, seen| {
                        assert_eq!(pid, 4248);
                        assert_eq!(seen, image);
                        stopped_in_stop.set(stopped_in_stop.get() + 1);
                        released_for_stop.set(true);
                        Ok(())
                    }
                }),
                stop_elevated: Box::new(move || {
                    elevated_in_stop.set(elevated_in_stop.get() + 1);
                    Ok(())
                }),
            },
            budget(8_000, 0),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(stopped.get(), 1);
        assert_eq!(elevated.get(), 0);
    }

    #[test]
    fn unowned_port_is_retried_until_it_binds() {
        let checks = count();
        let stopped = count();
        let checks_in_bind = Rc::clone(&checks);
        let stopped_in_stop = Rc::clone(&stopped);
        let result = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(move |_host, _port| {
                    let seen = checks_in_bind.get();
                    checks_in_bind.set(seen + 1);
                    seen >= 1
                }),
                owners_of: Box::new(|_port| Vec::new()),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(checks.get(), 2);
        assert_eq!(stopped.get(), 0);
    }

    #[test]
    fn unowned_port_fails_when_nobody_is_listening() {
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            &[],
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new(|_port| Vec::new()),
                stop: Box::new(|_pid, _image| Ok(())),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(0, 2_000),
        )
        .unwrap_err();
        assert!(err.is_code(ErrorCode::CoreSpawnFailed));
        assert!(
            err.message
                .contains("could not be bound and no process is listening"),
            "{}",
            err.message
        );
        assert!(err.message.contains("0.0.0.0:17890"), "{}", err.message);
    }

    #[test]
    fn root_owned_listener_asks_the_helper_once() {
        let bin = TempBin::new();
        let image = bin.image();
        let elevated = count();
        let elevated_in_stop = Rc::clone(&elevated);
        let err = release_blocked_ports(
            &[target("mixed", "0.0.0.0", 17890)],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new({
                    let image = image.clone();
                    move |_port| {
                        vec![ListenOwner {
                            pid: 4248,
                            image: image.clone(),
                        }]
                    }
                }),
                stop: Box::new(|_pid, _image| {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "root"))
                }),
                stop_elevated: Box::new(move || {
                    elevated_in_stop.set(elevated_in_stop.get() + 1);
                    Ok(())
                }),
            },
            budget(8_000, 0),
        )
        .unwrap_err();
        assert_eq!(elevated.get(), 1);
        assert!(err.message.contains("still in use"), "{}", err.message);
        assert!(err.message.contains("(pid 4248)"), "{}", err.message);
    }

    #[test]
    fn foreign_port_blocks_stopping_our_other_listener() {
        let bin = TempBin::new();
        let image = bin.image();
        let stopped = count();
        let stopped_in_stop = Rc::clone(&stopped);
        let err = release_blocked_ports(
            &[
                target("mixed", "0.0.0.0", 17890),
                target("clash API", "127.0.0.1", 19090),
            ],
            from_ref(&bin.path),
            &mut Fake {
                bindable: Box::new(|_host, _port| false),
                owners_of: Box::new({
                    let image = image.clone();
                    move |port| {
                        if port == 17890 {
                            vec![ListenOwner {
                                pid: 4248,
                                image: image.clone(),
                            }]
                        } else {
                            vec![ListenOwner {
                                pid: 9,
                                image: "caddy".to_string(),
                            }]
                        }
                    }
                }),
                stop: Box::new(move |_pid, _image| {
                    stopped_in_stop.set(stopped_in_stop.get() + 1);
                    Ok(())
                }),
                stop_elevated: Box::new(|| Ok(())),
            },
            budget(8_000, 2_000),
        )
        .unwrap_err();
        assert!(err.message.contains("clash API"), "{}", err.message);
        assert!(err.message.contains("127.0.0.1:19090"), "{}", err.message);
        assert!(err.message.contains("caddy"), "{}", err.message);
        assert!(err.message.contains("(pid 9)"), "{}", err.message);
        assert_eq!(stopped.get(), 0);
    }
}
