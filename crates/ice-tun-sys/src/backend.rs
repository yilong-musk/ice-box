// SPDX-License-Identifier: GPL-3.0-or-later

//! The platform backend contract for TUN capture.
//!
//! Ownership model, health requirements, and recovery outcomes are defined in
//! `docs/tun.md` ("Ownership and health contract").

use crate::error::{ErrorCode, TunError};
use crate::journal::{CidrRecord, DnsSnapshot, RouteRecord, TunJournal};

/// Validated TUN capture parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunConfig {
    /// macOS requires a `utun<N>` numeric suffix.
    pub interface_name: Option<String>,
    pub addresses: Vec<String>,
    pub mtu: u16,
    pub stack: TunStack,
    pub auto_route: bool,
    pub strict_route: bool,
    /// Whether this backend performs OS-level DNS interception; macOS native
    /// sing-box leaves system DNS alone.
    pub dns_hijack: bool,
    /// Resolvers to install as system DNS when `dns_hijack` is on. macOS and
    /// Linux install exactly this list and reject an empty one; Windows never
    /// reads it.
    pub hijack_dns_servers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunStack {
    Gvisor,
    System,
    Mixed,
}

impl TunStack {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gvisor => "gvisor",
            Self::System => "system",
            Self::Mixed => "mixed",
        }
    }
}

/// `supported == false` means the host can never start a TUN transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunCapability {
    pub supported: bool,
    /// Stable, human-readable, and free of privileged internals.
    pub reason: Option<String>,
    pub ipv4: bool,
    /// Best effort; never presented as "all traffic".
    pub ipv6: bool,
    pub dns_hijack: bool,
}

/// Result of the side-effect-free `prepare` step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedTun {
    pub config: TunConfig,
}

/// Capture applied, as the journal must record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedTun {
    pub interface_name: Option<String>,
    pub interface_id: Option<String>,
    pub addresses: Vec<CidrRecord>,
    pub routes: Vec<RouteRecord>,
    /// Config-required, not just the owned subset.
    pub expected_addresses: Vec<String>,
    /// Config-required, not just the owned subset.
    pub expected_routes: Vec<String>,
    pub dns_before: Option<DnsSnapshot>,
    pub dns_after: Option<DnsSnapshot>,
    /// For the shell to adopt; `None` when no external core is started.
    pub core_pid: Option<u32>,
}

impl AppliedTun {
    pub fn from_journal(journal: &TunJournal) -> Self {
        Self {
            interface_name: journal.interface_name.clone(),
            interface_id: journal.interface_id.clone(),
            addresses: journal.addresses.clone(),
            routes: journal.routes.clone(),
            expected_addresses: journal.expected_addresses.clone(),
            expected_routes: journal.expected_routes.clone(),
            dns_before: journal.dns_before.clone(),
            dns_after: journal.dns_after.clone(),
            // The journal does not record the pid; recovery never re-adopts.
            core_pid: None,
        }
    }
}

/// Health of an applied capture (`docs/tun.md`, "Ownership and health
/// contract").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunHealth {
    pub interface_up: bool,
    pub addresses_present: bool,
    pub routes_owned: bool,
    pub dns_consistent: bool,
    /// Loopback and control endpoints stay reachable.
    pub control_path_reachable: bool,
    /// No owned resource remains; an empty list is never read as "clean".
    pub nothing_owned: bool,
}

impl TunHealth {
    /// Only then may a transition claim capture as enabled.
    pub fn all_ok(&self) -> bool {
        self.interface_up
            && self.addresses_present
            && self.routes_owned
            && self.dns_consistent
            && self.control_path_reachable
    }
}

/// Outcome of an explicit recovery attempt (startup or watchdog retry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    NothingToDo,
    Cleaned,
    /// Capture stays disabled until an explicit retry verifies cleanup.
    RecoveryRequired,
    ForeignJournal,
}

/// The platform backend contract (`docs/tun.md`, "Ownership and health
/// contract").
pub trait TunBackend {
    /// Never performs OS mutations.
    fn capability(&self) -> TunCapability;

    fn prepare(&self, config: &TunConfig) -> Result<PreparedTun, TunError>;

    /// Journals after each mutation boundary.
    fn apply(&mut self, prepared: &PreparedTun) -> Result<AppliedTun, TunError>;

    /// Reports state; never fails merely because resources are gone.
    fn verify(&self, applied: &AppliedTun) -> Result<TunHealth, TunError>;

    fn restore(&mut self, applied: &AppliedTun) -> Result<(), TunError>;

    fn recover(&mut self, journal: &TunJournal) -> Result<RecoveryOutcome, TunError>;

    /// Default no-op; the native backend stops through its coordinator.
    fn stop_elevated_core(&mut self) -> Result<(), TunError> {
        Ok(())
    }

    /// Default no-op; see the trait contract in `docs/tun.md`.
    fn reapply_dns_if_stale(&mut self, _applied: &AppliedTun) -> Result<bool, TunError> {
        Ok(false)
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;

    fn attach_journal(&mut self, _path: std::path::PathBuf) {}

    /// Resolvers already configured on the host, used only to resolve proxy
    /// server names when no public resolver returned a genuine answer.
    ///
    /// Loopback stubs are dropped: querying them makes another process send
    /// port 53 into the TUN and back into the DNS engine.
    fn direct_dns_bootstrap(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Keep at most two non-loopback IP resolvers.
pub fn bootstrap_dns_addresses(servers: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for server in servers {
        let Ok(ip) = server.parse::<std::net::IpAddr>() else {
            continue;
        };
        if ip.is_loopback() || ip.is_unspecified() || out.contains(&server) {
            continue;
        }
        out.push(server);
        if out.len() == 2 {
            break;
        }
    }
    out
}

/// Shared granular journal update used by all TUN backends.
pub(crate) fn record_journal_step(
    path: Option<&std::path::Path>,
    owner_token: &str,
    step: &str,
    mutate: impl FnOnce(&mut TunJournal),
) -> Result<(), TunError> {
    let Some(path) = path else {
        return Ok(());
    };
    let mut journal = TunJournal::load(path)?
        .unwrap_or_else(|| TunJournal::new("unknown".into(), owner_token.to_string()));
    journal.last_completed_step = step.to_string();
    journal.updated_at = ice_tun_journal::now_rfc3339();
    mutate(&mut journal);
    journal.save(path)
}

/// An empty list is a caller bug: the backend does not invent a second pair.
pub(crate) fn require_hijack_dns_servers(config: &TunConfig) -> Result<Vec<String>, TunError> {
    if config.hijack_dns_servers.is_empty() {
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            "dns_hijack requires the probed DNS resolver list",
        ))
    } else {
        Ok(config.hijack_dns_servers.clone())
    }
}

/// Reject a capture request whose platform cannot run TUN at all.
pub fn unsupported_capability(reason: impl Into<String>) -> TunCapability {
    TunCapability {
        supported: false,
        reason: Some(reason.into()),
        ipv4: false,
        ipv6: false,
        dns_hijack: false,
    }
}
