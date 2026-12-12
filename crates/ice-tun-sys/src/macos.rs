// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS TUN backend (`docs/tun.md`).
//!
//! Identity: recovery verifies by interface name *and* the utun numeric index
//! recorded in the journal — never "any utun". DNS: sing-box never mutates OS
//! DNS; with `dns_hijack` the backend points the primary network service at the
//! probed resolvers on [`TunConfig::hijack_dns_servers`].

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::backend::{
    AppliedTun, PreparedTun, RecoveryOutcome, TunBackend, TunCapability, TunConfig, TunHealth,
};
use crate::coordinator::CoreCoordinator;
use crate::error::{ErrorCode, TunError};
use crate::journal::{steps, CidrRecord, DnsSnapshot, JournalState, RouteRecord, TunJournal};
use crate::routes;
use crate::routes::netmask_to_prefix;

/// Probe floor for a free utun index (keep `utun0..5` used by other
/// software untouched; probe a higher index, else fail closed).
const UTUN_PROBE_FLOOR: u32 = 200;
/// Bounded wait for the kernel to create the adapter after the elevated
/// core starts (dev `sudo` runner / helper hand-off: sing-box may take a
/// moment to bring the utun up).
const INTERFACE_APPEAR_TRIES: u32 = 15;
const INTERFACE_APPEAR_DELAY_MS: u64 = 200;
/// Bounded wait for the adapter to converge to the *required* addresses and
/// routes after it appears (dual-stack + full-route locks: a tun that lost
/// one family or route must fail closed, not be recorded as owned).
const APPLY_CONVERGE_TRIES: u32 = 15;
const APPLY_CONVERGE_DELAY_MS: u64 = 200;
/// Bounded retry when a DNS probe errors (unknown). Fail closed after this
/// many attempts so a single transient `networksetup` failure is not treated
/// as a lost capture, without stalling the verify watchdog.
const DNS_PROBE_TRIES: u32 = 5;
const DNS_PROBE_DELAY_MS: u64 = 50;
/// Bounded wait for the kernel to tear down the adapter after a core stop
/// (spike: SIGTERM removes routes + interface; `kill -9` flushes them with
/// the fd close within ~2 s).
const INTERFACE_TEARDOWN_TRIES: u32 = 10;
const INTERFACE_TEARDOWN_DELAY_MS: u64 = 200;
/// Wait for a physical NIC to own `0.0.0.0` before starting the core (why:
/// `docs/tun.md`, "macOS").
const DEFAULT_ROUTE_TRIES: u32 = 10;
const DEFAULT_ROUTE_DELAY_MS: u64 = 150;

/// Interface names that must not be used as sing-box `route.default_interface`.
/// Covers macOS utun/ipsec and Windows Wintun/TAP/Teredo/loopback leftovers.
/// `ppp*` is deliberately allowed because PPPoE broadband uplinks use `ppp0`.
pub fn is_tunnel_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("utun")
        || lower.starts_with("tun")
        || lower.starts_with("ipsec")
        || lower.starts_with("wintun")
        || lower.starts_with("tap")
        || lower.starts_with("isatap")
        || lower.starts_with("teredo")
        || lower.starts_with("6to4")
        || lower.starts_with("loopback")
}

/// Whether `name` is a plausible sing-box `route.default_interface` value.
/// Allows Windows NIC names (`Ethernet`, `Wi-Fi`, localized strings) while
/// rejecting path separators and control characters.
pub fn plausible_pin_interface_name(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name.len() > 256 || name.contains("..") {
        return false;
    }
    !name
        .chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\' | '\0'))
}

/// BSD-style names (`en0`, `bridge0`). Rejects tunnels and path-like strings.
pub fn outbound_interface_is_safe(name: &str) -> bool {
    if name.is_empty() || name.len() > 16 || is_tunnel_interface(name) {
        return false;
    }
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric())
}

/// Pin Direct / proxy dials to the pre-TUN default NIC so a leftover tunnel
/// cannot become the detected outbound interface.
pub fn pin_outbound_interface(config_path: &Path, iface: &str) -> Result<(), TunError> {
    if !plausible_pin_interface_name(iface) || is_tunnel_interface(iface) {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("refusing to pin outbound interface {iface:?}"),
        ));
    }
    let raw = fs::read(config_path).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("read config to pin default interface: {err}"),
        )
    })?;
    let mut cfg: serde_json::Value = serde_json::from_slice(&raw).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("parse config to pin default interface: {err}"),
        )
    })?;
    let route = cfg
        .as_object_mut()
        .ok_or_else(|| TunError::new(ErrorCode::TunApplyFailed, "config root must be an object"))?
        .entry("route")
        .or_insert_with(|| serde_json::json!({}));
    let route = route.as_object_mut().ok_or_else(|| {
        TunError::new(ErrorCode::TunApplyFailed, "config route must be an object")
    })?;
    route.insert(
        "default_interface".into(),
        serde_json::Value::String(iface.to_string()),
    );
    route.insert(
        "auto_detect_interface".into(),
        serde_json::Value::Bool(false),
    );
    let encoded = serde_json::to_vec_pretty(&cfg).map_err(|err| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("encode pinned default interface: {err}"),
        )
    })?;
    write_pinned_config_atomic(config_path, &encoded)
}

fn write_pinned_config_atomic(path: &Path, bytes: &[u8]) -> Result<(), TunError> {
    let tmp_name = format!(
        ".{}.pin.{}.tmp",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&tmp_name),
        _ => PathBuf::from(&tmp_name),
    };
    if let Err(err) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("write pinned default interface {}: {err}", tmp.display()),
        ));
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("replace pinned default interface {}: {err}", path.display()),
        )
    })
}

/// Result of probing a kernel interface index (`if_nametoindex`) on macOS.
/// Distinguishes host-free fakes (`Unsupported`, which fall back to
/// `utun_index`) from a real host where the interface is absent (`Missing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceIndexProbe {
    Unsupported,
    Missing,
    Found(u32),
}

/// Host state of one interface as reported by `ifconfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacInterfaceState {
    /// Interface is up (flags contain `UP`).
    pub up: bool,
    /// Addresses as CIDRs (e.g. `10.0.0.1/30`, `fdfe:dcba:9876::1/126`).
    pub addresses: Vec<String>,
}

/// Host reads the macOS backend needs. Implementations must be read-only:
/// they never mutate the OS. `ProcessMacOsHost` shells out to `ifconfig` /
/// `route`; tests inject a fake.
pub trait MacOsHost {
    /// All interface names (`ifconfig -l`).
    fn list_interface_names(&self) -> Result<Vec<String>, TunError>;
    /// Parsed state of one interface; `None` when it does not exist.
    fn interface_state(&self, name: &str) -> Result<Option<MacInterfaceState>, TunError>;
    /// The interface the kernel routes `destination` through
    /// (`route -n get`). `None` when no route exists (or the command
    /// reports no gateway).
    fn route_interface(&self, destination: &str) -> Result<Option<String>, TunError>;
    /// The network service owning the default route — the service whose DNS
    /// `dns_hijack` mutates. `None` when it cannot be determined.
    fn dns_service(&self) -> Result<Option<String>, TunError>;
    /// Current DNS server list configured for one network service.
    fn dns_servers(&self, service: &str) -> Result<Vec<String>, TunError>;
    /// Kernel interface index (`if_nametoindex`) when available on the host.
    /// Defaults to `Unsupported` on host-free fakes (which fall back to `utun_index`).
    fn interface_index(&self, _name: &str) -> InterfaceIndexProbe {
        InterfaceIndexProbe::Unsupported
    }
    /// Network service bound to `interface` (avoids re-probing the default
    /// route when `apply` already resolved `default_iface`).
    fn dns_service_for_interface(&self, _interface: &str) -> Result<Option<String>, TunError> {
        self.dns_service()
    }
    /// Whether `service` still exists in macOS network services. `Ok(None)` on
    /// host-free fakes that do not track service deletion.
    fn service_exists(&self, _service: &str) -> Result<Option<bool>, TunError> {
        Ok(None)
    }
    /// Single-command check for whether any kernel routes still point to `name`
    /// (`netstat -rn` on macOS). `Ok(None)` falls back to per-destination probes.
    fn has_routes_for_interface(&self, _name: &str) -> Result<Option<bool>, TunError> {
        Ok(None)
    }
}

/// The utun numeric index, or `None` when the name is not `utun<N>`.
/// This index is the macOS kernel's adapter identity (T0 lock).
pub fn utun_index(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("utun")?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Host reads via subprocess (`ifconfig`, `route`). Read-only.
#[derive(Debug, Default)]
pub struct ProcessMacOsHost;

fn run_command(program: &str, args: &[&str]) -> Result<CommandOutput, TunError> {
    let output = Command::new(program).args(args).output().map_err(|err| {
        TunError::new(
            ErrorCode::TunHealthcheckFailed,
            format!("run {program}: {err}"),
        )
    })?;
    Ok(CommandOutput {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

struct CommandOutput {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl MacOsHost for ProcessMacOsHost {
    fn list_interface_names(&self) -> Result<Vec<String>, TunError> {
        let out = run_command("ifconfig", &["-l"])?;
        if out.status != Some(0) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!("ifconfig -l failed: {}", out.stderr.trim()),
            ));
        }
        Ok(parse_ifconfig_l(&out.stdout))
    }

    fn interface_state(&self, name: &str) -> Result<Option<MacInterfaceState>, TunError> {
        let out = run_command("ifconfig", &[name])?;
        if out.status != Some(0) {
            // `ifconfig <missing>` exits non-zero: the interface does not exist.
            return Ok(None);
        }
        Ok(parse_ifconfig_state(&out.stdout, name))
    }

    fn route_interface(&self, destination: &str) -> Result<Option<String>, TunError> {
        // IPv6 lookups need the explicit `-inet6` family on macOS.
        // `route -n get` accepts an address, not CIDR notation. The backend's
        // journal stores route prefixes because that is the ownership contract,
        // so probe a representative address inside the prefix. This also
        // avoids asking for `::`, which macOS treats as the default route.
        let probe = routes::route_probe_address(destination);
        let args: &[&str] = if probe.contains(':') {
            &["-n", "get", "-inet6", &probe]
        } else {
            &["-n", "get", &probe]
        };
        let out = run_command("route", args)?;
        if out.status != Some(0) {
            // No route to the destination (e.g. after teardown): nothing owned.
            return Ok(None);
        }
        Ok(parse_route_interface(&out.stdout))
    }

    fn dns_service(&self) -> Result<Option<String>, TunError> {
        let Some(interface) = self.route_interface("0.0.0.0")? else {
            return Ok(None);
        };
        self.dns_service_for_interface(&interface)
    }

    fn dns_service_for_interface(&self, interface: &str) -> Result<Option<String>, TunError> {
        let order = run_command("networksetup", &["-listnetworkserviceorder"])?;
        if order.status != Some(0) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "networksetup -listnetworkserviceorder failed: {}",
                    order.stderr.trim()
                ),
            ));
        }
        Ok(parse_service_order_for_device(&order.stdout, interface))
    }

    fn service_exists(&self, service: &str) -> Result<Option<bool>, TunError> {
        let out = run_command("networksetup", &["-listallnetworkservices"])?;
        if out.status != Some(0) {
            return Ok(None);
        }
        let found = out.stdout.lines().skip(1).any(|line| {
            let trimmed = line.trim();
            let clean = trimmed.strip_prefix('*').map(str::trim).unwrap_or(trimmed);
            clean == service
        });
        Ok(Some(found))
    }

    fn interface_index(&self, name: &str) -> InterfaceIndexProbe {
        #[cfg(unix)]
        {
            let Ok(c_name) = std::ffi::CString::new(name) else {
                return InterfaceIndexProbe::Missing;
            };
            // SAFETY: `c_name` is a valid NUL-terminated string; `if_nametoindex`
            // is a pure read-only kernel lookup returning 0 if missing.
            let idx = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
            if idx == 0 {
                InterfaceIndexProbe::Missing
            } else {
                InterfaceIndexProbe::Found(idx)
            }
        }
        #[cfg(not(unix))]
        {
            let _ = name;
            InterfaceIndexProbe::Unsupported
        }
    }

    fn has_routes_for_interface(&self, name: &str) -> Result<Option<bool>, TunError> {
        let out = run_command("netstat", &["-rn"])?;
        if out.status != Some(0) {
            return Ok(None);
        }
        Ok(Some(parse_netstat_rn_has_interface(&out.stdout, name)))
    }

    fn dns_servers(&self, service: &str) -> Result<Vec<String>, TunError> {
        let out = run_command("networksetup", &["-getdnsservers", service])?;
        if out.status != Some(0) {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "networksetup -getdnsservers {service} failed: {}",
                    out.stderr.trim()
                ),
            ));
        }
        Ok(parse_dns_servers(&out.stdout))
    }
}

/// `ifconfig -l` → space-separated interface names.
pub fn parse_ifconfig_l(output: &str) -> Vec<String> {
    output.split_whitespace().map(str::to_string).collect()
}

/// Parse `ifconfig <name>` for the interface's up-flag and address list.
/// Returns `None` when the output is not for `name`.
pub fn parse_ifconfig_state(output: &str, name: &str) -> Option<MacInterfaceState> {
    let mut lines = output.lines();
    let first = lines.next()?;
    if !first.starts_with(&format!("{name}:")) {
        return None;
    }
    let up = first
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once('>'))
        .is_some_and(|(flags, _)| flags.split(',').any(|flag| flag == "UP"));
    let mut addresses = Vec::new();
    for line in lines {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("inet ") {
            // `inet 10.0.0.1 --> 10.0.0.2 netmask 0xfffffffc`
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let addr = tokens.first()?;
            let netmask = tokens
                .iter()
                .position(|t| *t == "netmask")
                .and_then(|i| tokens.get(i + 1))
                .and_then(|nm| netmask_to_prefix(nm));
            if let Some(prefix) = netmask {
                addresses.push(format!("{addr}/{prefix}"));
            }
        } else if let Some(rest) = line.strip_prefix("inet6 ") {
            // `inet6 fdfe:dcba:9876::1 prefixlen 126`
            // link-local lines carry `%utun420 ... scopeid 0xf` — strip the scope.
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            let addr = tokens.first()?.split('%').next()?;
            let prefix = tokens
                .iter()
                .position(|t| *t == "prefixlen")
                .and_then(|i| tokens.get(i + 1))
                .and_then(|p| p.parse::<u32>().ok());
            if let Some(prefix) = prefix {
                addresses.push(format!("{addr}/{prefix}"));
            }
        }
    }
    Some(MacInterfaceState { up, addresses })
}

/// `route -n get <dest>` → the `interface:` line.
pub fn parse_route_interface(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix("interface: ").map(str::to_string))
}

/// `networksetup -listallhardwareports` → the hardware port name behind
/// `device` (e.g. `Wi-Fi` behind `en0`).
pub fn parse_hardware_port(output: &str, device: &str) -> Option<String> {
    let mut port: Option<String> = None;
    for line in output.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Hardware Port: ") {
            port = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("Device: ") {
            if rest.trim() == device {
                return port;
            }
        }
    }
    None
}

/// `networksetup -listnetworkserviceorder` → the enabled network service name
/// bound to `device` (`Device: en0`, `Device: ppp0`, etc.), skipping `(*)`
/// disabled entries and disambiguating duplicate hardware ports.
pub fn parse_service_order_for_device(output: &str, device: &str) -> Option<String> {
    let mut current_enabled: Option<String> = None;
    for line in output.lines() {
        let line = line.trim();
        if line.contains("Hardware Port:") && line.contains("Device:") {
            let matches_device = line
                .split_once("Device:")
                .map(|(_, rhs)| rhs.trim_end_matches(')').trim() == device)
                .unwrap_or(false);
            if matches_device {
                if let Some(service) = current_enabled.take() {
                    return Some(service);
                }
            }
            current_enabled = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix('(') {
            if let Some((label, name)) = rest.split_once(')') {
                let label = label.trim();
                if !label.is_empty() && label.chars().all(|c| c.is_ascii_digit()) {
                    let name = name.trim();
                    current_enabled = (!name.is_empty()).then(|| name.to_string());
                } else {
                    current_enabled = None;
                }
            }
        }
    }
    None
}

/// Whether macOS `netstat -rn` output contains any route whose `Netif` column
/// equals `name`.
pub fn parse_netstat_rn_has_interface(output: &str, name: &str) -> bool {
    for line in output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 4 || tokens[0] == "Destination" || tokens[3] == "Netif" {
            continue;
        }
        if tokens[3] == name {
            return true;
        }
    }
    false
}

/// `networksetup -listnetworkserviceorder` → the network service name that
/// uses `hardware_port` (the `(N) Name` line preceding its hardware-port
/// line; skips `(*)` disabled services).
pub fn parse_service_order(output: &str, hardware_port: &str) -> Option<String> {
    let mut previous: Option<String> = None;
    for line in output.lines() {
        let line = line.trim();
        if line.contains(&format!("Hardware Port: {hardware_port}")) {
            if let Some(service) = previous.take() {
                return Some(service);
            }
            continue;
        }
        // A service name line is `(N) Name` or `(*) Name`. The hardware-port
        // line above also starts with `(`, so it must be matched first.
        if let Some(rest) = line.strip_prefix('(') {
            if let Some(name) = rest.split_once(')') {
                let label = name.0.trim();
                if !label.is_empty() && label.chars().all(|c| c.is_ascii_digit()) {
                    previous = Some(name.1.trim().to_string());
                } else {
                    previous = None;
                }
            }
        }
    }
    None
}

/// `networksetup -getdnsservers <service>` → the configured DNS servers.
/// The output is the bare IP list (one per line, no header);
/// "There aren't any DNS Servers set on <service>." parses as empty.
pub fn parse_dns_servers(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("There aren't"))
        .filter(|line| line.parse::<std::net::IpAddr>().is_ok())
        .map(str::to_string)
        .collect()
}

/// Journal snapshot encoding: `"{service}\n{servers joined by ','}"`. The
/// service name is needed to restore / verify; the newline separator cannot
/// appear in a macOS service name.
fn dns_snapshot(service: &str, servers: &[String]) -> String {
    format!("{service}\n{}", servers.join(","))
}

fn dns_snapshot_parts(snapshot: &str) -> (String, Vec<String>) {
    let (service, servers) = snapshot.split_once('\n').unwrap_or((snapshot, ""));
    (
        service.to_string(),
        servers
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn validate_cidr(cidr: &str, ipv6: bool) -> Result<(), TunError> {
    let (addr, prefix) = cidr.split_once('/').ok_or_else(|| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address must be a CIDR, got {cidr}"),
        )
    })?;
    let prefix: u32 = prefix.parse().map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address has a non-numeric prefix: {cidr}"),
        )
    })?;
    let parsed: Result<(), _> = if ipv6 {
        addr.parse::<std::net::Ipv6Addr>().map(|_| ())
    } else {
        addr.parse::<std::net::Ipv4Addr>().map(|_| ())
    };
    parsed.map_err(|_| {
        TunError::new(
            ErrorCode::TunApplyFailed,
            format!("invalid tun address: {cidr}"),
        )
    })?;
    let max = if ipv6 { 128 } else { 32 };
    if prefix == 0 || prefix > max {
        return Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("tun address prefix must be in 1..={max}, got {prefix}"),
        ));
    }
    Ok(())
}

pub struct MacosTunBackend {
    owner_token: String,
    host: Box<dyn MacOsHost + Send>,
    coordinator: Box<dyn CoreCoordinator + Send>,
    config_path: PathBuf,
    journal_path: Option<PathBuf>,
}

/// Owned resources observed after full convergence: the required addresses
/// and routes the transition claims.
struct OwnedState {
    addresses: Vec<CidrRecord>,
    routes: Vec<RouteRecord>,
}

impl MacosTunBackend {
    pub fn new(
        owner_token: impl Into<String>,
        host: Box<dyn MacOsHost + Send>,
        coordinator: Box<dyn CoreCoordinator + Send>,
        config_path: PathBuf,
    ) -> Self {
        Self {
            owner_token: owner_token.into(),
            host,
            coordinator,
            config_path,
            journal_path: None,
        }
    }

    /// Attach the journal file the recovery driver uses; the backend updates
    /// it after every granular mutation boundary, exactly like a real backend.
    pub fn with_journal(mut self, path: PathBuf) -> Self {
        self.journal_path = Some(path);
        self
    }

    fn journal_record(
        &self,
        step: &str,
        mutate: impl FnOnce(&mut TunJournal),
    ) -> Result<(), TunError> {
        crate::backend::record_journal_step(
            self.journal_path.as_deref(),
            &self.owner_token,
            step,
            mutate,
        )
    }

    /// If stopping the core also fails, ownership is unknowable: fail closed.
    fn rollback_after_apply_failure(&mut self, apply_err: TunError) -> TunError {
        match self.coordinator.stop() {
            Ok(()) => apply_err,
            Err(stop_err) => TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "apply failed ({}) and elevated core cleanup was not verified ({})",
                    apply_err.message, stop_err.message
                ),
            ),
        }
    }

    /// Restore DNS before stopping the core when a DNS mutation was followed
    /// by an apply or journal failure. Either cleanup failure leaves ownership
    /// uncertain, so the caller must keep the system fail-closed.
    fn rollback_dns_after_apply_failure(
        &mut self,
        service: &str,
        before: &[String],
        apply_err: TunError,
    ) -> TunError {
        let dns_result = self.coordinator.set_dns(service, before);
        let core_result = self.coordinator.stop();
        match (dns_result, core_result) {
            (Ok(()), Ok(())) => apply_err,
            (dns_result, core_result) => {
                let dns_error = dns_result
                    .err()
                    .map(|err| err.message)
                    .unwrap_or_else(|| "ok".into());
                let core_error = core_result
                    .err()
                    .map(|err| err.message)
                    .unwrap_or_else(|| "ok".into());
                TunError::new(
                    ErrorCode::TunRecoveryRequired,
                    format!(
                        "apply failed ({}); DNS cleanup: {}; elevated core cleanup: {}",
                        apply_err.message, dns_error, core_error
                    ),
                )
            }
        }
    }

    /// Wait until `0.0.0.0` resolves to a physical NIC. Leftover TUN teardown
    /// can leave a utun as the default route for a short window; starting the
    /// elevated core in that window makes capture look healthy with no path
    /// off the host.
    fn wait_physical_default_interface(&self) -> Result<String, TunError> {
        let mut last = String::from("no default route");
        for _ in 0..DEFAULT_ROUTE_TRIES {
            match self.host.route_interface("0.0.0.0")? {
                Some(iface) if outbound_interface_is_safe(&iface) => return Ok(iface),
                Some(iface) => last = format!("default route still on {iface}"),
                None => last = "no default route".into(),
            }
            std::thread::sleep(Duration::from_millis(DEFAULT_ROUTE_DELAY_MS));
        }
        Err(TunError::new(
            ErrorCode::TunApplyFailed,
            format!("no physical default route before TUN start ({last})"),
        ))
    }

    /// Probe the lowest free `utun<N>` index at or above `from`. Read-only.
    fn probe_free_utun(&self, from: u32) -> Result<String, TunError> {
        let existing = self.host.list_interface_names()?;
        let used: std::collections::HashSet<u32> = existing
            .iter()
            .filter_map(|name| utun_index(name))
            .collect();
        (from..1000)
            .find(|index| !used.contains(index))
            .map(|index| format!("utun{index}"))
            .ok_or_else(|| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    format!("no free utun index in {from}..1000"),
                )
            })
    }

    /// Resolve the interface name for a transition: the explicit name when it
    /// is free, otherwise the collision-fallback probe at a higher index (T0
    /// spike §7 open item 2: probe a higher index, else fail closed).
    fn resolve_interface_name(&self, requested: Option<&str>) -> Result<String, TunError> {
        match requested {
            Some(name) => {
                let Some(index) = utun_index(name) else {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        format!("macOS requires a utun<N> interface name, got {name}"),
                    ));
                };
                if self
                    .host
                    .list_interface_names()?
                    .iter()
                    .any(|existing| existing == name)
                {
                    tracing::warn!(
                        name,
                        "utun interface name already in use; probing a free index"
                    );
                    self.probe_free_utun(index + 1)
                } else {
                    Ok(name.to_string())
                }
            }
            None => self.probe_free_utun(UTUN_PROBE_FLOOR),
        }
    }

    fn interface_id_matches(&self, name: &str, expected_id: &str) -> bool {
        if let Some(expected_ifindex) = expected_id.strip_prefix("ifindex:") {
            matches!(
                self.host.interface_index(name),
                InterfaceIndexProbe::Found(idx) if idx.to_string() == expected_ifindex
            )
        } else {
            utun_index(name).map(|i| i.to_string()).as_deref() == Some(expected_id)
        }
    }

    fn owned_interface_present(
        &self,
        name: &str,
        state: Option<&MacInterfaceState>,
        expected_id: Option<&str>,
    ) -> bool {
        match (state, expected_id) {
            (Some(_), Some(id)) => self.interface_id_matches(name, id),
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Owned resources observed after full convergence: the required
    /// addresses and routes the transition claims.
    fn observe_owned_state(
        &self,
        config: &TunConfig,
        name: &str,
        expected_id: Option<&str>,
    ) -> Result<OwnedState, TunError> {
        let expected_addresses = &config.addresses;
        let expected_routes = routes::auto_route_destinations(config);
        let mut last_diagnostic = String::from("interface not observed");
        for _ in 0..APPLY_CONVERGE_TRIES {
            let state = self.host.interface_state(name)?;
            let id_matches = expected_id.is_none_or(|id| self.interface_id_matches(name, id));
            let id_and_up = id_matches && state.as_ref().is_some_and(|iface| iface.up);
            let missing_addresses = if id_and_up {
                state.as_ref().map_or_else(
                    || expected_addresses.to_vec(),
                    |interface| {
                        expected_addresses
                            .iter()
                            .filter(|address| {
                                !interface
                                    .addresses
                                    .iter()
                                    .any(|actual| routes::cidr_matches(actual, address))
                            })
                            .cloned()
                            .collect::<Vec<_>>()
                    },
                )
            } else {
                expected_addresses.to_vec()
            };
            let addresses_ok = id_and_up && missing_addresses.is_empty();
            let mut missing_route = None;
            if addresses_ok {
                for destination in &expected_routes {
                    if self.route_resolves_to(destination, name)? {
                        continue;
                    }
                    missing_route = Some(format!(
                        "{destination} -> {}",
                        self.host
                            .route_interface(&routes::route_probe_address(destination))?
                            .unwrap_or_else(|| "<none>".into())
                    ));
                    break;
                }
            }
            let routes_ok = addresses_ok && missing_route.is_none();
            if routes_ok {
                let owned_addresses = expected_addresses
                    .iter()
                    .map(|cidr| CidrRecord {
                        cidr: cidr.clone(),
                        owned: true,
                    })
                    .collect();
                let owned_routes = expected_routes
                    .iter()
                    .map(|destination| RouteRecord {
                        destination: destination.clone(),
                        gateway: None,
                        metric: 0,
                        owned: true,
                    })
                    .collect();
                return Ok(OwnedState {
                    addresses: owned_addresses,
                    routes: owned_routes,
                });
            }
            let interface_summary = state.map_or_else(
                || "<missing>".to_string(),
                |interface| {
                    format!(
                        "up={} id_matches={} addresses={:?}",
                        interface.up, id_matches, interface.addresses
                    )
                },
            );
            last_diagnostic = format!(
                "{interface_summary}; missing_addresses={missing_addresses:?}; missing_route={missing_route:?}"
            );
            std::thread::sleep(Duration::from_millis(APPLY_CONVERGE_DELAY_MS));
        }
        Err(TunError::new(
            ErrorCode::TunHealthcheckFailed,
            format!(
                "interface {name} did not converge to the required addresses and routes within {} ms; last observation: {last_diagnostic}",
                APPLY_CONVERGE_TRIES * APPLY_CONVERGE_DELAY_MS as u32
            ),
        ))
    }

    /// Whether any probe inside `destination` resolves to `name`.
    ///
    /// A single probe can be shadowed by a more-specific local route:
    /// sing-box keeps the LAN subnet on the host route, so a LAN inside a
    /// broad auto-route range (e.g. `128.0.0.0/1`) resolves the base probe to
    /// the LAN interface instead of the utun. Spreading the probes accepts
    /// the route as owned when any probe still resolves to the adapter; a
    /// fully missing route fails every probe.
    fn route_resolves_to(&self, destination: &str, name: &str) -> Result<bool, TunError> {
        for probe in routes::route_probe_addresses(destination) {
            if self.host.route_interface(&probe)?.as_deref() == Some(name) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether any journaled owned route still resolves to `name`.
    fn owned_routes_remain(&self, applied: &AppliedTun, name: &str) -> Result<bool, TunError> {
        if !applied.routes.iter().any(|r| r.owned) {
            return Ok(false);
        }
        if let Some(has_routes) = self.host.has_routes_for_interface(name)? {
            return Ok(has_routes);
        }
        for route in applied.routes.iter().filter(|r| r.owned) {
            if self.route_resolves_to(&route.destination, name)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Probe whether live DNS still matches the journaled `dns_after` snapshot.
    ///
    /// `None` means the probe itself failed (unknown). Fail-closed callers
    /// must not treat unknown as consistent, and must not treat unknown as
    /// "not owned".
    fn dns_matches_after(&self, after: &DnsSnapshot) -> Option<bool> {
        self.dns_matches_after_retries(after, DNS_PROBE_TRIES, DNS_PROBE_DELAY_MS, false)
    }

    /// Apply-path wait: keep probing until the adapter-appear deadline (retrying
    /// both probe errors and not-yet-propagated reads), then fail closed
    /// (`tun.healthcheck_failed`) if DNS still does not match (TUN-1).
    fn dns_matches_after_until_deadline(&self, after: &DnsSnapshot) -> Option<bool> {
        self.dns_matches_after_retries(
            after,
            INTERFACE_APPEAR_TRIES,
            INTERFACE_APPEAR_DELAY_MS,
            true,
        )
    }

    fn dns_matches_after_retries(
        &self,
        after: &DnsSnapshot,
        tries: u32,
        delay_ms: u64,
        wait_for_match: bool,
    ) -> Option<bool> {
        let (service, expected) = dns_snapshot_parts(&after.platform_snapshot);
        let mut last_err = None;
        let mut saw_ok = false;
        for attempt in 0..tries {
            match self.host.dns_servers(&service) {
                Ok(current) if current == expected => return Some(true),
                Ok(_) if !wait_for_match => return Some(false),
                Ok(_) => {
                    saw_ok = true;
                    last_err = None;
                    if attempt + 1 < tries {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                }
                Err(err) => {
                    last_err = Some(err);
                    if attempt + 1 < tries {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                }
            }
        }
        if let Some(err) = last_err {
            tracing::error!(
                error = %err,
                service = %service,
                tries,
                "macos tun dns probe failed"
            );
            None
        } else if saw_ok {
            Some(false)
        } else {
            None
        }
    }

    /// `(dns_consistent, dns_owned)` for an applied capture.
    ///
    /// Unknown probe → not consistent (cannot mark enabled) and still owned
    /// (cannot mark cleanup complete).
    fn dns_verify_flags(&self, applied: &AppliedTun) -> (bool, bool) {
        match &applied.dns_after {
            None => (true, false),
            Some(after) => match self.dns_matches_after(after) {
                Some(true) => {
                    let mutated = applied.dns_before.as_ref() != Some(after);
                    (true, mutated)
                }
                Some(false) => (false, false),
                None => {
                    let (service, _) = dns_snapshot_parts(&after.platform_snapshot);
                    if matches!(self.host.service_exists(&service), Ok(Some(false))) {
                        (false, false)
                    } else {
                        (false, true)
                    }
                }
            },
        }
    }
}

impl TunBackend for MacosTunBackend {
    fn direct_dns_bootstrap(&self) -> Vec<String> {
        let Ok(Some(service)) = self.host.dns_service() else {
            return Vec::new();
        };
        let Ok(servers) = self.host.dns_servers(&service) else {
            return Vec::new();
        };
        crate::backend::bootstrap_dns_addresses(servers)
    }

    fn capability(&self) -> TunCapability {
        TunCapability {
            supported: true,
            reason: None,
            ipv4: true,
            ipv6: true,
            // The elevated coordinator can run `networksetup`; `dns_hijack`
            // routes DNS through the sing-box engine (see the module docs).
            dns_hijack: true,
        }
    }

    fn prepare(&self, config: &TunConfig) -> Result<PreparedTun, TunError> {
        if config.addresses.is_empty() {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config requires at least one address",
            ));
        }
        // Dual-stack requirement (`docs/tun.md`): an IPv4-only tun installs no IPv6
        // routes and silently leaks IPv6; IPv4 itself is mandatory.
        if !routes::has_v4(&config.addresses) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config must include an IPv4 address (IPv4 is mandatory)",
            ));
        }
        if !routes::has_v6(&config.addresses) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "tun config must include an IPv6 address (dual-stack lock: an IPv4-only tun silently leaks IPv6)",
            ));
        }
        for cidr in &config.addresses {
            validate_cidr(cidr, cidr.contains(':'))?;
        }
        if !(1280..=9000).contains(&config.mtu) {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                format!("tun mtu must be in 1280..=9000, got {}", config.mtu),
            ));
        }
        let interface_name = self.resolve_interface_name(config.interface_name.as_deref())?;
        Ok(PreparedTun {
            config: TunConfig {
                interface_name: Some(interface_name),
                ..config.clone()
            },
        })
    }

    fn apply(&mut self, prepared: &PreparedTun) -> Result<AppliedTun, TunError> {
        let config = &prepared.config;
        let Some(name) = config.interface_name.as_deref() else {
            return Err(TunError::new(
                ErrorCode::TunApplyFailed,
                "prepare must resolve the interface name before apply",
            ));
        };
        // The required address / route sets are the verification contract:
        // the journal records both what we own and what the config required,
        // and every later check compares against the required sets.
        let expected_addresses = config.addresses.clone();
        let expected_routes = routes::auto_route_destinations(config);

        // Snapshot the physical default NIC and its DNS service *before*
        // auto_route. Launch restore often follows leftover TUN teardown: the
        // kernel may still list a utun as default, and `auto_detect_interface`
        // would then bind Direct / proxy dials to that dying tunnel.
        let default_iface = self.wait_physical_default_interface()?;
        pin_outbound_interface(&self.config_path, &default_iface)?;
        let hijack_service = if config.dns_hijack {
            match self.host.dns_service_for_interface(&default_iface)? {
                Some(service) => Some(service),
                None => {
                    return Err(TunError::new(
                        ErrorCode::TunApplyFailed,
                        "no network service found to point DNS at public resolvers",
                    ));
                }
            }
        } else {
            None
        };

        // Mutation boundary: the elevated core starts and sing-box creates
        // the adapter, assigns addresses, and installs routes in one go.
        let core_pid = self.coordinator.start_with_config(&self.config_path)?;
        // Bounded wait for the adapter to appear (kernel hand-off can lag
        // the process start by a moment).
        let mut state = None;
        for _ in 0..INTERFACE_APPEAR_TRIES {
            match self.host.interface_state(name) {
                Ok(Some(found)) => {
                    state = Some(found);
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    return Err(self.rollback_after_apply_failure(err));
                }
            }
            std::thread::sleep(Duration::from_millis(INTERFACE_APPEAR_DELAY_MS));
        }
        if state.is_none() {
            // The core claims success but the adapter never appeared: stop
            // it (fail closed) so nothing half-owned survives.
            return Err(self.rollback_after_apply_failure(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                format!(
                    "core started but interface {name} is not present after {} ms",
                    INTERFACE_APPEAR_TRIES * INTERFACE_APPEAR_DELAY_MS as u32
                ),
            )));
        }
        // Lock to the live kernel `if_nametoindex` when available so a
        // recreated utun with the same name cannot spoof our identity; host-free
        // fakes (`Unsupported`) fall back to `utun_index`, while `Missing`
        // fails closed instead of downgrading.
        let interface_id = match self.host.interface_index(name) {
            InterfaceIndexProbe::Found(idx) => Some(format!("ifindex:{idx}")),
            InterfaceIndexProbe::Missing => {
                return Err(self.rollback_after_apply_failure(TunError::new(
                    ErrorCode::TunHealthcheckFailed,
                    format!("interface {name} vanished before kernel ifindex could be recorded"),
                )));
            }
            InterfaceIndexProbe::Unsupported => utun_index(name).map(|index| index.to_string()),
        };

        // Journal INTERFACE_CREATED; a failed journal write rolls the mutation
        // back (stop the core — the kernel removes the adapter).
        if let Err(err) = self.journal_record(steps::INTERFACE_CREATED, |journal| {
            journal.interface_name = Some(name.to_string());
            journal.interface_id = interface_id.clone();
            journal.expected_addresses = expected_addresses.clone();
            journal.expected_routes = expected_routes.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        // Dual-stack + full-route locks at apply time: the interface must
        // carry every required address and every required route must resolve
        // to it before anything is recorded as owned.
        let observed = match self.observe_owned_state(config, name, interface_id.as_deref()) {
            Ok(observed) => observed,
            Err(err) => {
                return Err(self.rollback_after_apply_failure(err));
            }
        };

        if let Err(err) = self.journal_record(steps::ADDRESSES_ASSIGNED, |journal| {
            journal.addresses = observed.addresses.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        if let Err(err) = self.journal_record(steps::ROUTES_ADDED, |journal| {
            journal.routes = observed.routes.clone();
        }) {
            return Err(self.rollback_after_apply_failure(err));
        }

        // DNS interception (last mutation): point the primary service's DNS
        // at public resolvers so queries enter the TUN and the config's
        // `hijack-dns` rule answers from the DNS engine. Journal the
        // snapshot; a failed journal write restores the previous resolvers.
        let mut dns_before = None;
        let mut dns_after = None;
        if let Some(service) = hijack_service.as_deref() {
            let before = match self.host.dns_servers(service) {
                Ok(servers) => servers,
                Err(err) => return Err(self.rollback_after_apply_failure(err)),
            };
            dns_before = Some(DnsSnapshot {
                platform_snapshot: dns_snapshot(service, &before),
            });
            let target = match crate::backend::require_hijack_dns_servers(config) {
                Ok(target) => target,
                Err(err) => return Err(self.rollback_after_apply_failure(err)),
            };
            if let Err(err) = self.coordinator.set_dns(service, &target) {
                return Err(self.rollback_dns_after_apply_failure(service, &before, err));
            }
            dns_after = Some(DnsSnapshot {
                platform_snapshot: dns_snapshot(service, &target),
            });
            if let Err(err) = self.journal_record(steps::DNS_APPLIED, |journal| {
                journal.dns_before = dns_before.clone();
                journal.dns_after = dns_after.clone();
            }) {
                return Err(self.rollback_dns_after_apply_failure(service, &before, err));
            }
            // TUN-1: unknown DNS after hijack is not "consistent". Keep
            // probing up to the adapter-appear deadline, then fail closed.
            if let Some(after) = &dns_after {
                if self.dns_matches_after_until_deadline(after) != Some(true) {
                    return Err(self.rollback_dns_after_apply_failure(
                        service,
                        &before,
                        TunError::new(
                            ErrorCode::TunHealthcheckFailed,
                            format!(
                                "DNS on {service} did not match the applied snapshot after {} ms",
                                INTERFACE_APPEAR_TRIES * INTERFACE_APPEAR_DELAY_MS as u32
                            ),
                        ),
                    ));
                }
            }
        }

        Ok(AppliedTun {
            interface_name: Some(name.to_string()),
            interface_id,
            addresses: observed.addresses,
            routes: observed.routes,
            expected_addresses,
            expected_routes,
            dns_before,
            dns_after,
            core_pid: Some(core_pid),
        })
    }

    fn verify(&self, applied: &AppliedTun) -> Result<TunHealth, TunError> {
        let name = applied.interface_name.as_deref();
        let Some(name) = name else {
            // No interface was ever claimed: nothing owned — unless DNS is
            // still applied (recovery must restore it before reporting
            // clean, so `nothing_owned` must be false while the platform
            // still carries the applied `after` snapshot, and a failed DNS
            // probe must not look clean either).
            let (_dns_consistent, dns_owned) = self.dns_verify_flags(applied);
            return Ok(TunHealth {
                interface_up: false,
                addresses_present: false,
                routes_owned: false,
                dns_consistent: !dns_owned,
                control_path_reachable: true,
                nothing_owned: !dns_owned,
            });
        };
        let expected_id = applied.interface_id.as_deref();
        let state = self.host.interface_state(name)?;
        // Identity lock: exact name AND kernel ifindex (or utun index on fakes)
        // must match the journal.
        let id_matches =
            state.is_some() && expected_id.is_some_and(|id| self.interface_id_matches(name, id));
        let interface_up = state.as_ref().is_some_and(|state| state.up && id_matches);
        // Exact-address lock: every address the config *required* must still
        // be on our interface.
        let addresses_present = id_matches
            && state.as_ref().is_some_and(|state| {
                applied.expected_addresses.iter().all(|addr| {
                    state
                        .addresses
                        .iter()
                        .any(|actual| routes::cidr_matches(actual, addr))
                })
            });
        // Full-route lock: every required destination must still resolve to
        // our interface; a foreign interface reusing the name does not count.
        let mut routes_owned = id_matches;
        if routes_owned {
            for destination in &applied.expected_routes {
                if !self.route_resolves_to(destination, name)? {
                    routes_owned = false;
                    break;
                }
            }
        }
        let control_path = self.host.route_interface("127.0.0.1")?;
        let control_path_reachable = control_path.as_deref().is_some_and(|iface| iface != name);
        // DNS consistency: the primary service must still carry the resolvers
        // the apply recorded (compare against the *after* snapshot; an
        // external DNS change is never silently overwritten by restore).
        // A failed probe is unknown: not consistent (fail the enable
        // transition) and still owned (do not report cleanup complete).
        let (dns_consistent, dns_owned) = self.dns_verify_flags(applied);
        let our_interface_gone = !self.owned_interface_present(name, state.as_ref(), expected_id);
        let foreign_reused_name = state.is_some() && our_interface_gone;
        // Skip the extra route-table scan when our interface is still present
        // (nothing_owned is already false) or when a foreign interface took the name.
        let owned_routes_remain = if !our_interface_gone {
            true
        } else if foreign_reused_name {
            false
        } else {
            self.owned_routes_remain(applied, name)?
        };
        let nothing_owned = our_interface_gone && !owned_routes_remain && !dns_owned;
        let health = TunHealth {
            interface_up,
            addresses_present,
            routes_owned,
            dns_consistent,
            control_path_reachable,
            nothing_owned,
        };
        if !health.all_ok() {
            tracing::warn!(
                ?health,
                name,
                "macos tun verify disagrees; expected addresses {:?}, routes {:?}",
                applied.expected_addresses,
                applied.expected_routes
            );
        }
        Ok(health)
    }

    fn restore(&mut self, applied: &AppliedTun) -> Result<(), TunError> {
        let mut restore_error: Option<TunError> = None;
        let record_err = |slot: &mut Option<TunError>, err: TunError| {
            if slot.is_none() {
                *slot = Some(err);
            } else {
                tracing::warn!(
                    error = %err,
                    "macos restore: suppressing secondary error after earlier failure"
                );
            }
        };

        // Release first: stopping the core must not depend on journal
        // durability, and a failed stop must not skip independent DNS cleanup.
        let core_stopped = match self.coordinator.stop() {
            Ok(()) => {
                tracing::info!("macos restore: elevated core stopped");
                true
            }
            Err(err) => {
                record_err(
                    &mut restore_error,
                    TunError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!("stop core during restore: {}", err.message),
                    ),
                );
                false
            }
        };

        if let Err(err) = self.journal_record(steps::RESTORE_STARTED, |_| {}) {
            record_err(&mut restore_error, err);
        }

        let expected_id = applied.interface_id.as_deref();
        let name = applied.interface_name.as_deref();
        let mut interface_gone = name.is_none();
        let mut foreign_reused_name = false;
        if let Some(name) = name {
            let mut last_probe_err: Option<TunError> = None;
            for attempt in 0..INTERFACE_TEARDOWN_TRIES {
                match self.host.interface_state(name) {
                    Ok(state) => {
                        last_probe_err = None;
                        if !self.owned_interface_present(name, state.as_ref(), expected_id) {
                            foreign_reused_name = state.is_some();
                            interface_gone = true;
                            break;
                        }
                    }
                    Err(err) => {
                        last_probe_err = Some(err);
                    }
                }
                if !core_stopped {
                    break;
                }
                if attempt + 1 < INTERFACE_TEARDOWN_TRIES {
                    std::thread::sleep(Duration::from_millis(INTERFACE_TEARDOWN_DELAY_MS));
                }
            }
            if let Some(err) = last_probe_err {
                record_err(&mut restore_error, err);
            } else if !interface_gone {
                record_err(
                    &mut restore_error,
                    TunError::new(
                        ErrorCode::TunRecoveryRequired,
                        format!(
                            "interface {name} still present after core stop; removal needs the privileged helper"
                        ),
                    ),
                );
            } else {
                tracing::info!(
                    name,
                    foreign_reused_name,
                    "macos restore: interface teardown verified"
                );
            }
        }

        let mut routes_clean = false;
        if interface_gone {
            if let Some(name) = name {
                if foreign_reused_name {
                    routes_clean = true;
                } else {
                    match self.owned_routes_remain(applied, name) {
                        Ok(true) => {
                            record_err(
                                &mut restore_error,
                                TunError::new(
                                    ErrorCode::TunRecoveryRequired,
                                    format!("owned routes still resolve to {name} after core stop"),
                                ),
                            );
                        }
                        Ok(false) => {
                            routes_clean = true;
                        }
                        Err(err) => {
                            record_err(&mut restore_error, err);
                        }
                    }
                }
            } else {
                routes_clean = true;
            }
        }

        if routes_clean {
            if let Err(err) = self.journal_record(steps::ROUTES_REMOVED, |journal| {
                journal.routes.clear();
                journal.expected_routes.clear();
            }) {
                record_err(&mut restore_error, err);
            }
        }
        if interface_gone && routes_clean {
            if let Err(err) = self.journal_record(steps::INTERFACE_REMOVED, |journal| {
                journal.interface_name = None;
                journal.interface_id = None;
                journal.addresses.clear();
                journal.expected_addresses.clear();
            }) {
                record_err(&mut restore_error, err);
            }
        }

        // DNS restore runs regardless of core/interface/route errors so the
        // primary service is never left stranded on public resolvers.
        if let Some(after) = &applied.dns_after {
            let (service, expected) = dns_snapshot_parts(&after.platform_snapshot);
            match self.host.dns_servers(&service) {
                Ok(current) if current == expected => {
                    let (_, before) = dns_snapshot_parts(
                        applied
                            .dns_before
                            .as_ref()
                            .map(|b| b.platform_snapshot.as_str())
                            .unwrap_or(""),
                    );
                    if let Err(err) = self.coordinator.set_dns(&service, &before) {
                        record_err(&mut restore_error, err);
                    } else if let Err(err) = self.journal_record(steps::DNS_RESTORED, |journal| {
                        journal.dns_before = None;
                        journal.dns_after = None;
                    }) {
                        record_err(&mut restore_error, err);
                    }
                }
                Ok(_) => {
                    record_err(
                        &mut restore_error,
                        TunError::new(
                            ErrorCode::TunRecoveryRequired,
                            "system DNS no longer matches the journal's dns_after snapshot; external change preserved",
                        ),
                    );
                }
                Err(err) => {
                    if matches!(self.host.service_exists(&service), Ok(Some(false))) {
                        tracing::warn!(
                            service = %service,
                            "network service no longer exists during DNS restore; clearing DNS journal record"
                        );
                        if let Err(jerr) = self.journal_record(steps::DNS_RESTORED, |journal| {
                            journal.dns_before = None;
                            journal.dns_after = None;
                        }) {
                            record_err(&mut restore_error, jerr);
                        }
                    } else {
                        record_err(&mut restore_error, err);
                    }
                }
            }
        }
        match restore_error {
            Some(err) => Err(TunError::new(
                ErrorCode::TunRecoveryRequired,
                format!(
                    "restore cleanup completed with unrecoverable state: {}",
                    err.message
                ),
            )),
            None => Ok(()),
        }
    }

    fn recover(&mut self, journal: &TunJournal) -> Result<RecoveryOutcome, TunError> {
        if journal.state == JournalState::Clean {
            return Ok(RecoveryOutcome::NothingToDo);
        }
        let applied = AppliedTun::from_journal(journal);
        if applied.interface_name.is_none() && applied.dns_after.is_none() {
            self.coordinator.stop()?;
        }
        // kill -9 residue: the kernel already removed the adapter and flushed
        // its routes; verification alone proves cleanup.
        let health = self.verify(&applied)?;
        if health.nothing_owned {
            return Ok(RecoveryOutcome::Cleaned);
        }
        // Otherwise run the idempotent release (stop any remaining core) and
        // re-verify against the updated journal. Never enables capture.
        match self.restore(&applied) {
            Ok(()) => {}
            Err(err) if err.code == ErrorCode::TunRecoveryRequired => {
                return Ok(RecoveryOutcome::RecoveryRequired);
            }
            Err(err) => return Err(err),
        }
        let health = self.verify(&applied)?;
        if health.nothing_owned {
            Ok(RecoveryOutcome::Cleaned)
        } else {
            Ok(RecoveryOutcome::RecoveryRequired)
        }
    }

    fn stop_elevated_core(&mut self) -> Result<(), TunError> {
        // The coordinator is the only component allowed to signal the
        // root-owned core; after a helper restart its Stop reclaims the core
        // recorded in the app's pid file instead of no-op'ing.
        self.coordinator.stop()
    }

    fn reapply_dns_if_stale(&mut self, applied: &AppliedTun) -> Result<bool, TunError> {
        let Some(after) = &applied.dns_after else {
            return Ok(false);
        };
        let (service, expected) = dns_snapshot_parts(&after.platform_snapshot);
        let current = self.host.dns_servers(&service)?;
        if current == expected {
            return Ok(false);
        }
        let before = applied
            .dns_before
            .as_ref()
            .map(|b| dns_snapshot_parts(&b.platform_snapshot).1)
            .unwrap_or_default();
        // Only heal DHCP resets (`current.is_empty()`) or reversions to the
        // pre-TUN baseline; preserve intentional external DNS overrides.
        if !current.is_empty() && current != before {
            tracing::warn!(
                service,
                ?current,
                ?expected,
                "external macOS DNS change detected while TUN is active; preserving without overwriting"
            );
            return Ok(false);
        }
        self.coordinator.set_dns(&service, &expected)?;
        tracing::info!(
            service,
            ?expected,
            "re-applied TUN DNS after wake / network change"
        );
        Ok(true)
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn attach_journal(&mut self, path: PathBuf) {
        self.journal_path = Some(path);
    }
}

#[cfg(test)]
mod parsing_tests {
    use super::*;

    #[test]
    fn tunnel_interface_names_are_rejected_as_outbound_pin() {
        assert!(is_tunnel_interface("utun8"));
        assert!(is_tunnel_interface("utun420"));
        assert!(is_tunnel_interface("tun0"));
        assert!(is_tunnel_interface("ipsec0"));
        assert!(is_tunnel_interface("Wintun"));
        assert!(is_tunnel_interface("Wintun 2"));
        assert!(is_tunnel_interface("TAP-Windows Adapter V9"));
        assert!(is_tunnel_interface("Loopback Pseudo-Interface 1"));
        assert!(!is_tunnel_interface("ppp0"));
        assert!(!is_tunnel_interface("en0"));
        assert!(!is_tunnel_interface("bridge0"));
        assert!(!is_tunnel_interface("Ethernet"));
        assert!(!is_tunnel_interface("Wi-Fi"));
        assert!(outbound_interface_is_safe("en0"));
        assert!(outbound_interface_is_safe("bridge0"));
        assert!(!outbound_interface_is_safe("utun8"));
        assert!(!outbound_interface_is_safe("en0/../tmp"));
        assert!(!outbound_interface_is_safe("Wi-Fi"));
        assert!(plausible_pin_interface_name("Wi-Fi"));
        assert!(plausible_pin_interface_name("以太网"));
        assert!(!plausible_pin_interface_name("en0/../tmp"));
    }

    #[test]
    fn pin_outbound_interface_sets_route_keys() {
        let dir = std::env::temp_dir().join(format!(
            "ice-tun-pin-iface-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"inbounds":[],"route":{"final":"direct"}}"#).unwrap();
        pin_outbound_interface(&path, "en0").expect("pin");
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg["route"]["default_interface"], "en0");
        assert_eq!(cfg["route"]["auto_detect_interface"], false);
        assert_eq!(cfg["route"]["final"], "direct");
        pin_outbound_interface(&path, "Wi-Fi").expect("windows nic");
        pin_outbound_interface(&path, "utun8").expect_err("tunnel");
        pin_outbound_interface(&path, "Wintun").expect_err("wintun");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ifconfig_l_splits_names() {
        assert_eq!(
            parse_ifconfig_l("lo0 gif0 stf0 en0 en1 utun0 utun1\n"),
            ["lo0", "gif0", "stf0", "en0", "en1", "utun0", "utun1"]
        );
        assert!(parse_ifconfig_l("").is_empty());
    }

    #[test]
    fn ifconfig_state_parses_up_flag_and_dual_stack_addresses() {
        let output = "utun420: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 9000\n\
\tinet 10.0.0.1 --> 10.0.0.2 netmask 0xfffffffc\n\
\tinet6 fe80::1234:5678:9abc:def0%utun420 prefixlen 64 scopeid 0xf\n\
\tinet6 fdfe:dcba:9876::1 prefixlen 126\n";
        let state = parse_ifconfig_state(output, "utun420").expect("parse");
        assert!(state.up);
        assert_eq!(
            state.addresses,
            [
                "10.0.0.1/30",
                "fe80::1234:5678:9abc:def0/64",
                "fdfe:dcba:9876::1/126"
            ],
            "link-local scope suffix stripped, netmask converted to prefix"
        );
    }

    #[test]
    fn ifconfig_state_down_and_wrong_name() {
        let down = "utun9: flags=8002<POINTOPOINT,MULTICAST> mtu 9000\n";
        let state = parse_ifconfig_state(down, "utun9").expect("parse");
        assert!(!state.up);
        assert!(state.addresses.is_empty());
        assert!(
            parse_ifconfig_state(down, "utun10").is_none(),
            "output for another interface is not claimed"
        );
    }

    #[test]
    fn route_get_parses_interface() {
        let output = "   route to: 8.8.8.8\n\
     destination: default\n\
            mask: default\n\
         gateway: 192.168.5.1\n\
       interface: en0\n\
           flags: <UP,GATEWAY,DONE,STATIC,PRCLONING>\n";
        assert_eq!(parse_route_interface(output).as_deref(), Some("en0"));
        assert_eq!(parse_route_interface("no route here\n"), None);
    }

    #[test]
    fn utun_index_parses_numeric_suffix_only() {
        assert_eq!(utun_index("utun420"), Some(420));
        assert_eq!(utun_index("utun0"), Some(0));
        assert_eq!(utun_index("utun"), None);
        assert_eq!(utun_index("tun0"), None);
        assert_eq!(utun_index("utunx"), None);
    }

    #[test]
    fn hardware_port_parser_maps_device_to_port() {
        let output = "Hardware Port: Wi-Fi\n\
            Device: en0\n\
            Ethernet Address: aa:bb\n\
            \n\
            Hardware Port: USB 10/100/1000 LAN\n\
            Device: en7\n\
            Ethernet Address: cc:dd\n";
        assert_eq!(parse_hardware_port(output, "en0").as_deref(), Some("Wi-Fi"));
        assert_eq!(
            parse_hardware_port(output, "en7").as_deref(),
            Some("USB 10/100/1000 LAN")
        );
        assert_eq!(parse_hardware_port(output, "en9"), None);
        assert_eq!(parse_hardware_port("no ports", "en0"), None);
    }

    #[test]
    fn service_order_parser_maps_hardware_port_to_service() {
        let output = "An asterisk (*) denotes that a network service is disabled.\n\
            (1) Wi-Fi\n\
            (Hardware Port: Wi-Fi, Device: en0)\n\
            \n\
            (2) USB 10/100/1000 LAN\n\
            (Hardware Port: USB 10/100/1000 LAN, Device: en7)\n";
        assert_eq!(
            parse_service_order(output, "Wi-Fi").as_deref(),
            Some("Wi-Fi")
        );
        assert_eq!(
            parse_service_order(output, "USB 10/100/1000 LAN").as_deref(),
            Some("USB 10/100/1000 LAN")
        );
        assert_eq!(parse_service_order(output, "Thunderbolt"), None);
    }

    #[test]
    fn dns_servers_parser_reads_configured_list_and_empty_state() {
        // Real `networksetup -getdnsservers` output: bare IP list, no header.
        let output = "9.9.9.9\n1.0.0.1\n";
        assert_eq!(parse_dns_servers(output), ["9.9.9.9", "1.0.0.1"]);
        let single = "1.0.0.1\n";
        assert_eq!(parse_dns_servers(single), ["1.0.0.1"]);
        let empty = "There aren't any DNS Servers set on Wi-Fi.\n";
        assert!(parse_dns_servers(empty).is_empty());
        assert!(parse_dns_servers("garbage\nnot-an-ip\n").is_empty());
    }

    #[test]
    fn dns_snapshot_roundtrips_service_and_servers() {
        let servers: Vec<String> = ["9.9.9.9", "1.0.0.1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let snap = dns_snapshot("Wi-Fi", &servers);
        assert_eq!(
            dns_snapshot_parts(&snap),
            ("Wi-Fi".to_string(), servers.clone())
        );
        let empty = dns_snapshot("Wi-Fi", &[]);
        assert_eq!(dns_snapshot_parts(&empty), ("Wi-Fi".to_string(), vec![]));
    }

    #[test]
    fn service_order_for_device_skips_disabled_supports_pppoe_and_disambiguates_ports() {
        let output = "An asterisk (*) denotes that a network service is disabled.\n\
            (*) Disabled Dock\n\
            (Hardware Port: USB 10/100/1000 LAN, Device: en7)\n\
            \n\
            (1) Dock A\n\
            (Hardware Port: USB 10/100/1000 LAN, Device: en7)\n\
            \n\
            (2) Dock B\n\
            (Hardware Port: USB 10/100/1000 LAN, Device: en8)\n\
            \n\
            (3) Fiber PPPoE\n\
            (Hardware Port: PPPoE, Device: ppp0)\n";
        assert_eq!(
            parse_service_order_for_device(output, "en7").as_deref(),
            Some("Dock A")
        );
        assert_eq!(
            parse_service_order_for_device(output, "en8").as_deref(),
            Some("Dock B")
        );
        assert_eq!(
            parse_service_order_for_device(output, "ppp0").as_deref(),
            Some("Fiber PPPoE")
        );
        assert_eq!(parse_service_order_for_device(output, "en9"), None);
    }

    #[test]
    fn ifconfig_flags_and_netstat_rn_parsing() {
        let no_up = "utun420: flags=8050<POINTOPOINT,RUNNING,MULTICAST,DUPLEX> mtu 9000\n";
        let state = parse_ifconfig_state(no_up, "utun420").expect("parsed");
        assert!(!state.up, "DUPLEX must not falsely satisfy UP flag");

        let netstat = "\
Routing tables

Internet:
Destination        Gateway            Flags               Netif Expire
default            192.168.5.1        UGScg                 en0
128.0/1            utun420            USc               utun420

Internet6:
Destination        Gateway            Flags               Netif Expire
100::/8            utun420            USc               utun420
";
        assert!(parse_netstat_rn_has_interface(netstat, "utun420"));
        assert!(!parse_netstat_rn_has_interface(netstat, "utun421"));
    }
}
