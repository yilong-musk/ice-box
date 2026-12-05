// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS backend tests (shared host-free exit gate).
//!
//! Host-free on every CI platform: the backend logic runs against a fake
//! `MacOsHost` (simulated `ifconfig` / `route` state) and a fake
//! `CoreCoordinator` that starts/stops the "elevated core" by mutating the
//! same fake host. Proves: prepare validation + utun collision fallback,
//! journaled apply with rollback on journal-write failure, verify semantics,
//! fail-closed restore, kill-9 recovery, and the unsupported/factory paths.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ice_tun_sys::backend::{AppliedTun, RecoveryOutcome};
use ice_tun_sys::coordinator::CoreCoordinator;
use ice_tun_sys::journal::{steps, JournalState, TunJournal};
use ice_tun_sys::macos::{InterfaceIndexProbe, MacInterfaceState, MacOsHost};
use ice_tun_sys::routes;
#[cfg(target_os = "macos")]
use ice_tun_sys::ProcessMacOsHost;
use ice_tun_sys::{
    create_backend, DnsSnapshot, MacosTunBackend, PreparedTun, TunBackend, TunConfig, TunStack,
    UnsupportedTunBackend,
};
use ice_types::{ErrorCode, TunError};

const OWNER: &str = "ice-box:test-install-1";

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ice-tun-macos-{label}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn journal_path(dir: &std::path::Path) -> PathBuf {
    dir.join("tun-state.json")
}

fn config_path(dir: &std::path::Path) -> PathBuf {
    dir.join("config.json")
}

fn write_tun_config(dir: &std::path::Path, addresses: &[&str]) -> PathBuf {
    let path = config_path(dir);
    fs::write(
        &path,
        serde_json::json!({
            "inbounds": [
                { "type": "mixed", "tag": "mixed-in" },
                {
                    "type": "tun",
                    "tag": "tun-in",
                    "address": addresses,
                    "auto_route": true,
                    "strict_route": true
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    path
}

const FALLBACK_DNS: &[&str] = &["1.1.1.1", "9.9.9.9"];

fn with_public_dns(config: &mut TunConfig, servers: &[&str]) {
    config.dns_hijack = true;
    config.hijack_dns_servers = servers.iter().map(|server| (*server).to_string()).collect();
}

fn mac_config() -> TunConfig {
    TunConfig {
        interface_name: Some("utun420".into()),
        addresses: vec!["10.0.0.1/30".into(), "fdfe:dcba:9876::1/126".into()],
        mtu: 9000,
        stack: TunStack::Gvisor,
        auto_route: true,
        strict_route: true,
        dns_hijack: false,
        hijack_dns_servers: Vec::new(),
    }
}

/// Simulated OS state: interfaces + route table (destination → interface)
/// + per-service DNS server list.
#[derive(Default)]
struct HostState {
    interfaces: Vec<(String, MacInterfaceState)>,
    routes: HashMap<String, String>,
    dns: HashMap<String, Vec<String>>,
    /// When set, `dns_servers` fails instead of returning the live list.
    dns_probe_error: Option<String>,
    /// Optional per-interface kernel ifindex map (when `Some`, `interface_index`
    /// returns `Found`/`Missing` instead of `Unsupported`).
    ifindices: Option<HashMap<String, u32>>,
    /// Services marked deleted (`service_exists` returns `Ok(Some(false))`).
    deleted_services: Vec<String>,
}

/// Fake `MacOsHost` sharing one `HostState` with the fake coordinator.
#[derive(Clone)]
struct FakeHost {
    state: Arc<Mutex<HostState>>,
}

impl Default for FakeHost {
    fn default() -> Self {
        let host = Self {
            state: Arc::new(Mutex::new(HostState::default())),
        };
        // Physical default route so apply can pin `route.default_interface`
        // the same way a real host does after leftover TUN teardown.
        host.state
            .lock()
            .unwrap()
            .routes
            .insert("0.0.0.0/0".into(), "en0".into());
        host
    }
}

impl FakeHost {
    /// The fake primary network service.
    fn primary_service(&self) -> &'static str {
        "Wi-Fi"
    }

    fn set_dns(&self, service: &str, servers: Vec<String>) {
        self.state
            .lock()
            .unwrap()
            .dns
            .insert(service.into(), servers);
    }

    fn dns(&self, service: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .dns
            .get(service)
            .cloned()
            .unwrap_or_default()
    }

    fn fail_dns_probe(&self, message: impl Into<String>) {
        self.state.lock().unwrap().dns_probe_error = Some(message.into());
    }
}

impl FakeHost {
    fn add_utun(&self, name: &str, addresses: &[String]) {
        let mut state = self.state.lock().unwrap();
        state.interfaces.push((
            name.to_string(),
            MacInterfaceState {
                up: true,
                addresses: addresses.to_vec(),
            },
        ));
        let config = TunConfig {
            interface_name: Some(name.to_string()),
            addresses: addresses.to_vec(),
            mtu: 9000,
            stack: TunStack::Gvisor,
            auto_route: true,
            strict_route: true,
            dns_hijack: false,
            hijack_dns_servers: Vec::new(),
        };
        for destination in routes::auto_route_destinations(&config) {
            state.routes.insert(destination, name.to_string());
        }
        // Loopback always resolves via lo0, never via the tun.
        state.routes.insert("127.0.0.1".into(), "lo0".into());
    }

    fn remove_utun(&self, name: &str) {
        let mut state = self.state.lock().unwrap();
        state.interfaces.retain(|(existing, _)| existing != name);
        state.routes.retain(|_, iface| iface != name);
    }

    /// `kill -9` residue model: the kernel removes the interface and flushes
    /// its routes with the fd close (live-confirmed on macOS).
    fn simulate_kill9(&self) {
        self.remove_utun("utun420");
    }

    fn set_default_route(&self, iface: &str) {
        self.state
            .lock()
            .unwrap()
            .routes
            .insert("0.0.0.0/0".into(), iface.to_string());
    }

    fn has_utun(&self, name: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .any(|(existing, _)| existing == name)
    }
}

impl MacOsHost for FakeHost {
    fn list_interface_names(&self) -> Result<Vec<String>, TunError> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .map(|(name, _)| name.clone())
            .collect())
    }

    fn interface_state(&self, name: &str) -> Result<Option<MacInterfaceState>, TunError> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .interfaces
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, state)| state.clone()))
    }

    fn route_interface(&self, destination: &str) -> Result<Option<String>, TunError> {
        let state = self.state.lock().unwrap();
        let probe_v4 = destination.parse::<std::net::Ipv4Addr>().is_ok();
        let probe_v6 = destination.parse::<std::net::Ipv6Addr>().is_ok();
        if !probe_v4 && !probe_v6 {
            // Direct route-key probe (CIDR destination).
            return Ok(state.routes.get(destination).cloned());
        }
        // Probe address: resolve like the kernel — the most specific route
        // containing the address wins (a /32 host route beats the broad
        // auto-route ranges, which is how LAN exclusions shadow probes).
        let entries: Vec<(String, String)> = state
            .routes
            .iter()
            .map(|(key, iface)| (key.clone(), iface.clone()))
            .collect();
        let table: Vec<(String, u32)> = entries
            .iter()
            .map(|(key, _)| match key.split_once('/') {
                Some((net, bits)) => (net.to_string(), bits.parse().unwrap_or(0)),
                // Bare host routes (e.g. `127.0.0.1` → lo0) are /32 (or /128).
                None => (key.clone(), if key.contains(':') { 128 } else { 32 }),
            })
            .collect();
        Ok(routes::longest_prefix_route(&table, destination).map(|index| entries[index].1.clone()))
    }

    fn dns_service(&self) -> Result<Option<String>, TunError> {
        Ok(Some(self.primary_service().to_string()))
    }

    fn dns_servers(&self, service: &str) -> Result<Vec<String>, TunError> {
        let state = self.state.lock().unwrap();
        if let Some(message) = &state.dns_probe_error {
            return Err(TunError::new(
                ErrorCode::TunHealthcheckFailed,
                message.clone(),
            ));
        }
        Ok(state.dns.get(service).cloned().unwrap_or_default())
    }

    fn interface_index(&self, name: &str) -> InterfaceIndexProbe {
        let state = self.state.lock().unwrap();
        match &state.ifindices {
            None => InterfaceIndexProbe::Unsupported,
            Some(map) => match map.get(name) {
                Some(&idx) => InterfaceIndexProbe::Found(idx),
                None => InterfaceIndexProbe::Missing,
            },
        }
    }

    fn service_exists(&self, service: &str) -> Result<Option<bool>, TunError> {
        let state = self.state.lock().unwrap();
        if state.deleted_services.iter().any(|s| s == service) {
            Ok(Some(false))
        } else {
            Ok(None)
        }
    }
}

/// Fake elevated-core coordinator: "starts" sing-box by creating the utun on
/// the shared host (addresses read from the config file, mirroring the real
/// flow) and "stops" it by removing it — unless `remove_on_stop` is false
/// (a core that refuses to die / a stuck helper).
struct FakeCoreCoordinator {
    host: FakeHost,
    start_failure: Option<ErrorCode>,
    stop_failure: Option<ErrorCode>,
    dns_failure: Option<ErrorCode>,
    /// When true, `set_dns` returns `Ok(())` without mutating host DNS.
    noop_set_dns: bool,
    remove_on_stop: bool,
    /// When false, the adapter is created without its routes (a core that
    /// never converged): apply must fail closed.
    install_routes: bool,
    started: bool,
}

impl FakeCoreCoordinator {
    fn new(host: FakeHost) -> Self {
        Self {
            host,
            start_failure: None,
            stop_failure: None,
            dns_failure: None,
            noop_set_dns: false,
            remove_on_stop: true,
            install_routes: true,
            started: false,
        }
    }

    fn tun_addresses(config_path: &Path) -> Result<Vec<String>, TunError> {
        let raw = fs::read_to_string(config_path).map_err(|err| {
            TunError::new(ErrorCode::TunApplyFailed, format!("read config: {err}"))
        })?;
        let value: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
            TunError::new(ErrorCode::TunApplyFailed, format!("parse config: {err}"))
        })?;
        value
            .get("inbounds")
            .and_then(|v| v.as_array())
            .and_then(|inbounds| {
                inbounds
                    .iter()
                    .find(|i| i.get("type").and_then(|v| v.as_str()) == Some("tun"))
            })
            .and_then(|tun| tun.get("address").and_then(|v| v.as_array()))
            .map(|addresses| {
                addresses
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .ok_or_else(|| {
                TunError::new(
                    ErrorCode::TunApplyFailed,
                    "config has no tun inbound with addresses",
                )
            })
    }
}

impl CoreCoordinator for FakeCoreCoordinator {
    fn start_with_config(&mut self, config_path: &Path) -> Result<u32, TunError> {
        if let Some(code) = self.start_failure {
            return Err(TunError::new(code, "injected start failure"));
        }
        let addresses = Self::tun_addresses(config_path)?;
        if self.install_routes {
            self.host.add_utun("utun420", &addresses);
        } else {
            // Adapter without its route table: the backend must not claim it.
            let mut state = self.host.state.lock().unwrap();
            state.interfaces.push((
                "utun420".to_string(),
                MacInterfaceState {
                    up: true,
                    addresses: addresses.clone(),
                },
            ));
            state.routes.insert("127.0.0.1".into(), "lo0".into());
        }
        self.started = true;
        Ok(4242)
    }

    fn stop(&mut self) -> Result<(), TunError> {
        if let Some(code) = self.stop_failure {
            return Err(TunError::new(code, "injected stop failure"));
        }
        // The real runner always terminates the core; whether the adapter
        // disappears is host behavior, so the fake removes it unconditionally
        // (unless `remove_on_stop` simulates a stuck core/helper).
        if self.remove_on_stop {
            self.host.remove_utun("utun420");
        }
        self.started = false;
        Ok(())
    }

    fn set_dns(&mut self, service: &str, servers: &[String]) -> Result<(), TunError> {
        if let Some(code) = self.dns_failure {
            return Err(TunError::new(code, "injected DNS failure"));
        }
        if !self.noop_set_dns {
            self.host.set_dns(service, servers.to_vec());
        }
        Ok(())
    }
}

fn backend(
    dir: &std::path::Path,
    host: FakeHost,
    coordinator: FakeCoreCoordinator,
) -> MacosTunBackend {
    MacosTunBackend::new(
        OWNER,
        Box::new(host),
        Box::new(coordinator),
        config_path(dir),
    )
    .with_journal(journal_path(dir))
}

fn seed_preparing_journal(dir: &std::path::Path) {
    let mut journal = TunJournal::new("t-enable".into(), OWNER.into());
    journal
        .record(
            &journal_path(dir),
            JournalState::Preparing,
            steps::JOURNAL_PREPARING,
            |_| {},
        )
        .expect("journal preparing");
}

fn apply_ok(
    dir: &std::path::Path,
    host: &FakeHost,
    coordinator: FakeCoreCoordinator,
) -> AppliedTun {
    seed_preparing_journal(dir);
    write_tun_config(dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let prepared = backend(dir, host.clone(), coordinator)
        .prepare(&mac_config())
        .expect("prepare");
    backend(dir, host.clone(), FakeCoreCoordinator::new(host.clone()))
        .apply(&prepared)
        .expect("apply")
}

// --- prepare ---

#[test]
fn prepare_resolves_free_utun_when_unspecified() {
    let dir = temp_dir("prepare-none");
    let host = FakeHost::default();
    host.add_utun("utun0", &["1.2.3.4/32".into()]);
    host.add_utun("utun5", &["1.2.3.5/32".into()]);
    let prepared = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()))
        .prepare(&TunConfig {
            interface_name: None,
            ..mac_config()
        })
        .expect("probe free utun");
    assert_eq!(prepared.config.interface_name.as_deref(), Some("utun200"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prepare_uses_requested_name_when_free() {
    let dir = temp_dir("prepare-name");
    let host = FakeHost::default();
    let prepared = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()))
        .prepare(&mac_config())
        .expect("prepare");
    assert_eq!(prepared.config.interface_name.as_deref(), Some("utun420"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prepare_collision_probes_higher_index() {
    let dir = temp_dir("prepare-collision");
    let host = FakeHost::default();
    host.add_utun("utun420", &["1.2.3.4/32".into()]);
    let prepared = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()))
        .prepare(&mac_config())
        .expect("collision fallback");
    assert_eq!(
        prepared.config.interface_name.as_deref(),
        Some("utun421"),
        "occupied name must fall back to a higher free index"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prepare_rejects_ipv4_only_and_missing_ipv4() {
    let dir = temp_dir("prepare-families");
    let host = FakeHost::default();
    let bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));

    let ipv4_only = TunConfig {
        addresses: vec!["10.0.0.1/30".into()],
        ..mac_config()
    };
    let err = bk.prepare(&ipv4_only).expect_err("ipv4-only leaks IPv6");
    assert_eq!(err.code, ErrorCode::TunApplyFailed);
    assert!(err.message.contains("IPv6"));

    let ipv6_only = TunConfig {
        addresses: vec!["fdfe:dcba:9876::1/126".into()],
        ..mac_config()
    };
    let err = bk.prepare(&ipv6_only).expect_err("ipv4 is mandatory");
    assert_eq!(err.code, ErrorCode::TunApplyFailed);
    assert!(err.message.contains("IPv4"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prepare_rejects_bad_addresses_mtu_and_interface_name() {
    let dir = temp_dir("prepare-bad");
    let host = FakeHost::default();
    let bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));

    for cidr in ["10.0.0.1", "10.0.0.1/33", "10.0.0.1/0", "999.1.1.1/24"] {
        let bad = TunConfig {
            addresses: vec![cidr.into(), "fdfe:dcba:9876::1/126".into()],
            ..mac_config()
        };
        let err = bk.prepare(&bad).expect_err("bad cidr");
        assert_eq!(err.code, ErrorCode::TunApplyFailed, "case: {cidr}");
    }
    for cidr in ["fdfe:dcba:9876::1", "fdfe:dcba:9876::1/129", "10.0.0.1/24"] {
        let bad = TunConfig {
            addresses: vec!["10.0.0.1/30".into(), cidr.into()],
            ..mac_config()
        };
        let err = bk.prepare(&bad).expect_err("bad v6 cidr");
        assert_eq!(err.code, ErrorCode::TunApplyFailed, "case: {cidr}");
    }

    let low_mtu = TunConfig {
        mtu: 576,
        ..mac_config()
    };
    assert_eq!(
        bk.prepare(&low_mtu).expect_err("low mtu").code,
        ErrorCode::TunApplyFailed
    );

    for name in ["tun0", "utun", "utunx", "utun-1"] {
        let bad_name = TunConfig {
            interface_name: Some(name.into()),
            ..mac_config()
        };
        let err = bk.prepare(&bad_name).expect_err("bad utun name");
        assert_eq!(err.code, ErrorCode::TunApplyFailed, "case: {name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// --- apply / verify ---

#[test]
fn apply_journals_granular_steps_and_returns_observed_ownership() {
    let dir = temp_dir("apply-ok");
    let host = FakeHost::default();
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");

    assert_eq!(applied.interface_name.as_deref(), Some("utun420"));
    assert_eq!(applied.interface_id.as_deref(), Some("420"));
    assert_eq!(
        applied.addresses,
        mac_config()
            .addresses
            .iter()
            .map(|cidr| ice_tun_sys::CidrRecord {
                cidr: cidr.clone(),
                owned: true
            })
            .collect::<Vec<_>>()
    );
    assert!(
        !applied.routes.is_empty() && applied.routes.iter().all(|r| r.owned),
        "every observed route is recorded as owned"
    );
    assert!(
        applied.dns_before.is_none() && applied.dns_after.is_none(),
        "macOS never mutates DNS"
    );

    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert_eq!(journal.last_completed_step, steps::ROUTES_ADDED);
    assert_eq!(journal.interface_name.as_deref(), Some("utun420"));
    assert_eq!(journal.interface_id.as_deref(), Some("420"));
    assert_eq!(journal.addresses, applied.addresses);
    assert_eq!(journal.routes, applied.routes);

    let health = bk.verify(&applied).expect("verify");
    assert!(
        health.all_ok(),
        "applied capture must be healthy: {health:?}"
    );
    assert!(!health.nothing_owned);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_pins_physical_default_interface_before_start() {
    let dir = temp_dir("pin-default");
    let host = FakeHost::default();
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    bk.apply(&prepared).expect("apply");

    let cfg: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(config_path(&dir)).unwrap()).unwrap();
    assert_eq!(cfg["route"]["default_interface"], "en0");
    assert_eq!(cfg["route"]["auto_detect_interface"], false);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_refuses_leftover_utun_default_route() {
    let dir = temp_dir("leftover-default");
    let host = FakeHost::default();
    host.set_default_route("utun8");
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host, coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let err = bk.apply(&prepared).expect_err("leftover utun default");
    assert_eq!(err.code, ErrorCode::TunApplyFailed);
    assert!(
        err.message.contains("physical default route"),
        "unexpected error: {}",
        err.message
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_hijack_apply_verify_and_restore_round_trip() {
    let dir = temp_dir("dns-roundtrip");
    let host = FakeHost::default();
    // The router's DHCP resolver is what the backend must restore.
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, &["1.1.1.1", "9.9.9.9"]);
    let prepared = bk.prepare(&config).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");

    let (_, after_servers) = dns_parts(&applied);
    assert_eq!(
        after_servers,
        ["1.1.1.1", "9.9.9.9"],
        "system DNS is the list on the capture config"
    );
    assert!(
        host.dns("Wi-Fi") == after_servers,
        "the fake host received the public resolvers"
    );
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert_eq!(
        journal.last_completed_step,
        steps::DNS_APPLIED,
        "DNS is the last mutation boundary before ownership is returned"
    );
    assert!(journal.dns_before.is_some() && journal.dns_after.is_some());

    let health = bk.verify(&applied).expect("verify");
    assert!(health.all_ok(), "DNS hijack state must verify healthy");
    assert!(!health.nothing_owned, "DNS is still owned");

    bk.restore(&applied).expect("restore");
    assert_eq!(
        host.dns("Wi-Fi"),
        vec!["192.168.5.1".to_string()],
        "restore returns the DHCP resolver"
    );
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert!(
        journal.dns_before.is_none() && journal.dns_after.is_none(),
        "DNS_RESTORED clears the snapshot fields"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_restore_preserves_external_change_as_recovery_required() {
    let dir = temp_dir("dns-external");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");
    assert!(bk.verify(&applied).expect("verify").all_ok());

    // The user changed the DNS while capture was active: restore must not
    // overwrite it (compare-before-restore), and surfaces recovery_required.
    host.set_dns("Wi-Fi", vec!["8.8.8.8".into()]);
    let err = bk.restore(&applied).expect_err("external change preserved");
    assert_eq!(err.code, ErrorCode::TunRecoveryRequired);
    assert_eq!(host.dns("Wi-Fi"), vec!["8.8.8.8".to_string()]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_fails_closed_when_dns_probe_errors() {
    let dir = temp_dir("dns-probe-fail");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");
    assert!(bk.verify(&applied).expect("verify").all_ok());

    host.fail_dns_probe("injected dns probe failure");
    let health = bk.verify(&applied).expect("verify returns flags, not Err");
    assert!(
        !health.dns_consistent,
        "unknown DNS must not look consistent: {health:?}"
    );
    assert!(
        !health.all_ok(),
        "enable must fail closed while DNS is unknown: {health:?}"
    );
    assert!(
        !health.nothing_owned,
        "unknown DNS must not look like cleanup is complete: {health:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_apply_failure_rolls_back_the_core() {
    let dir = temp_dir("dns-apply-failure");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.dns_failure = Some(ErrorCode::TunPermissionRequired);
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let err = bk.apply(&prepared).expect_err("DNS failure");

    assert_eq!(err.code, ErrorCode::TunRecoveryRequired);
    assert!(!host.has_utun("utun420"), "DNS failure must stop the core");
    assert_eq!(host.dns("Wi-Fi"), vec!["192.168.5.1".to_string()]);
    let _ = fs::remove_dir_all(&dir);
}

fn dns_parts(applied: &AppliedTun) -> (Vec<String>, Vec<String>) {
    let parse = |snap: &Option<DnsSnapshot>| -> Vec<String> {
        snap.as_ref()
            .map(|s| {
                s.platform_snapshot
                    .split_once('\n')
                    .map(|(_, servers)| {
                        servers
                            .split(',')
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    };
    (parse(&applied.dns_before), parse(&applied.dns_after))
}

#[test]
fn recovery_without_interface_still_restores_applied_dns() {
    let dir = temp_dir("recover-dns");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let _applied = bk.apply(&prepared).expect("apply");

    // kill -9 residue: the kernel removed the adapter; DNS is still applied.
    host.simulate_kill9();
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    let outcome = bk.recover(&journal).expect("recover");
    assert_eq!(
        outcome,
        RecoveryOutcome::Cleaned,
        "recovery must restore the applied DNS before reporting clean"
    );
    assert_eq!(
        host.dns("Wi-Fi"),
        vec!["192.168.5.1".to_string()],
        "the DHCP resolver must be back"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_restores_dns_when_journal_writes_fail() {
    let dir = temp_dir("restore-dns-nojournal");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");
    assert_eq!(host.dns("Wi-Fi"), vec!["1.1.1.1", "9.9.9.9"]);

    // Make the existing journal unreadable after DNS has been applied. The
    // restore path must still release the core and restore the user's DNS.
    let journal = journal_path(&dir);
    fs::remove_file(&journal).unwrap();
    fs::create_dir(&journal).unwrap();
    let err = bk.restore(&applied).expect_err("journal writes fail");
    assert_eq!(err.code, ErrorCode::TunRecoveryRequired);
    assert!(!host.has_utun("utun420"));
    assert_eq!(host.dns("Wi-Fi"), vec!["192.168.5.1".to_string()]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_propagates_permission_required_without_records() {
    let dir = temp_dir("apply-permission");
    let host = FakeHost::default();
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.start_failure = Some(ErrorCode::TunPermissionRequired);
    let mut bk = backend(&dir, host.clone(), coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let err = bk.apply(&prepared).expect_err("permission required");
    assert_eq!(err.code, ErrorCode::TunPermissionRequired);

    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert_eq!(
        journal.last_completed_step,
        steps::JOURNAL_PREPARING,
        "no granular mutation records may exist after a refused start"
    );
    assert!(!host.has_utun("utun420"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_journal_write_failure_stops_core_and_rolls_back() {
    let dir = temp_dir("apply-rollback");
    // Force every journal write to fail: the journal path's parent is a file.
    let blocker = dir.join("blocker");
    fs::write(&blocker, b"x").unwrap();
    let broken_journal = blocker.join("tun-state.json");

    let host = FakeHost::default();
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = MacosTunBackend::new(
        OWNER,
        Box::new(host.clone()),
        Box::new(coordinator),
        config_path(&dir),
    )
    .with_journal(broken_journal);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let err = bk.apply(&prepared).expect_err("journal write failure");
    assert_eq!(err.code, ErrorCode::TunApplyFailed);

    assert!(
        !host.has_utun("utun420"),
        "an unjournaled resource must not survive: the core must be stopped"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_journal_write_and_stop_failure_is_recovery_required() {
    let dir = temp_dir("apply-rollback-uncertain");
    let blocker = dir.join("blocker");
    fs::write(&blocker, b"x").unwrap();
    let broken_journal = blocker.join("tun-state.json");

    let host = FakeHost::default();
    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.stop_failure = Some(ErrorCode::TunRestoreFailed);
    let mut bk = MacosTunBackend::new(
        OWNER,
        Box::new(host.clone()),
        Box::new(coordinator),
        config_path(&dir),
    )
    .with_journal(broken_journal);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let err = bk.apply(&prepared).expect_err("uncertain cleanup");
    assert_eq!(err.code, ErrorCode::TunRecoveryRequired);
    assert!(
        host.has_utun("utun420"),
        "stuck core leaves ownership uncertain"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_reports_missing_interface_as_not_owned() {
    let dir = temp_dir("verify-missing");
    let host = FakeHost::default();
    let applied = apply_ok(&dir, &host, FakeCoreCoordinator::new(host.clone()));
    let bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));

    let health = bk.verify(&applied).expect("verify");
    assert!(health.all_ok());

    host.simulate_kill9();
    let health = bk.verify(&applied).expect("verify after kill-9");
    assert!(!health.interface_up);
    assert!(!health.routes_owned);
    assert!(
        health.nothing_owned,
        "kernel cleaned the fd close; nothing owned"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_fails_closed_when_routes_do_not_converge() {
    let dir = temp_dir("apply-noroutes");
    let host = FakeHost::default();
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.install_routes = false; // the adapter appears without routes
    let mut bk = backend(&dir, host.clone(), coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let err = bk.apply(&prepared).expect_err("routes never converge");
    assert_eq!(err.code, ErrorCode::TunHealthcheckFailed);
    assert!(
        !host.has_utun("utun420"),
        "the core must be stopped when the capture does not converge"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_rejects_missing_required_address_family() {
    let dir = temp_dir("verify-missing-v6");
    let host = FakeHost::default();
    let applied = apply_ok(&dir, &host, FakeCoreCoordinator::new(host.clone()));
    let bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));

    assert!(bk.verify(&applied).expect("verify before").all_ok());

    // The interface silently lost its IPv6 address: the exact-address lock
    // must reject the capture even though the owned record for IPv6 was
    // written (the old self-referential check would pass).
    let mut state = host.state.lock().unwrap();
    state.interfaces[0]
        .1
        .addresses
        .retain(|addr| !addr.contains(':'));
    drop(state);
    let health = bk.verify(&applied).expect("verify after v6 loss");
    assert!(!health.addresses_present);
    assert!(!health.all_ok());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_rejects_partial_route_loss() {
    let dir = temp_dir("verify-route-loss");
    let host = FakeHost::default();
    let applied = apply_ok(&dir, &host, FakeCoreCoordinator::new(host.clone()));
    let bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));

    assert!(bk.verify(&applied).expect("verify before").all_ok());

    // One required sub-range no longer resolves to the tun: the full-route
    // lock must reject the capture (the old "any route remains" check would
    // pass).
    host.state.lock().unwrap().routes.remove("128.0.0.0/1");
    let health = bk.verify(&applied).expect("verify after route loss");
    assert!(!health.routes_owned);
    assert!(!health.all_ok());
    let _ = fs::remove_dir_all(&dir);
}

// --- restore / recover ---

#[test]
fn restore_cleans_and_journals_removal_steps() {
    let dir = temp_dir("restore-ok");
    let host = FakeHost::default();
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let applied = apply_ok(&dir, &host, coordinator);

    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    bk.restore(&applied).expect("restore");

    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert_eq!(journal.last_completed_step, steps::INTERFACE_REMOVED);
    assert!(journal.interface_name.is_none());
    assert!(journal.routes.is_empty());
    assert!(!host.has_utun("utun420"));

    let health = bk.verify(&applied).expect("verify after restore");
    assert!(health.nothing_owned);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_fails_closed_when_interface_survives_stop() {
    let dir = temp_dir("restore-stuck");
    let host = FakeHost::default();
    let applied = apply_ok(&dir, &host, FakeCoreCoordinator::new(host.clone()));

    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.remove_on_stop = false; // the core/helper refuses to release
    let mut bk = backend(&dir, host.clone(), coordinator);
    let err = bk.restore(&applied).expect_err("interface survives stop");
    assert_eq!(
        err.code,
        ErrorCode::TunRecoveryRequired,
        "uncertain cleanup must fail closed, not claim success"
    );
    assert!(
        host.has_utun("utun420"),
        "unverified resource is never deleted"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_stops_core_even_when_journal_writes_fail() {
    let dir = temp_dir("restore-nojournal");
    let host = FakeHost::default();
    let applied = apply_ok(&dir, &host, FakeCoreCoordinator::new(host.clone()));
    assert!(host.has_utun("utun420"));

    // The journal can no longer be written (its parent path is a file):
    // restore must still stop the elevated core and release the OS — the stop
    // must never depend on journal durability, or a persistent journal write
    // failure would leave the OS captured with no way through the UI.
    let blocker = dir.join("blocker");
    fs::write(&blocker, b"x").unwrap();
    let broken_journal = blocker.join("tun-state.json");
    let mut bk = MacosTunBackend::new(
        OWNER,
        Box::new(host.clone()),
        Box::new(FakeCoreCoordinator::new(host.clone())),
        config_path(&dir),
    )
    .with_journal(broken_journal);

    let err = bk.restore(&applied).expect_err("journal write fails");
    assert_eq!(err.code, ErrorCode::TunRecoveryRequired);
    assert!(
        !host.has_utun("utun420"),
        "the core must be stopped even when the journal cannot be written"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn route_check_accepts_lan_shadowed_auto_route_probe() {
    let dir = temp_dir("route-shadow");
    let host = FakeHost::default();
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);
    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");

    // A host whose LAN subnet lies inside a broad auto-route range (e.g.
    // 128.0.0.0/16 on en0): sing-box legitimately keeps the LAN route, so the
    // base probe 128.0.0.1 resolves to en0, not the utun. The spread probes
    // must still find the owned route; a single-probe check would fail the
    // full-route lock forever.
    host.state
        .lock()
        .unwrap()
        .routes
        .insert("128.0.0.0/16".into(), "en0".into());

    let health = bk.verify(&applied).expect("verify");
    assert!(
        health.all_ok(),
        "a LAN-shadowed route must still verify as owned: {health:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recover_kill9_residue_is_cleaned() {
    let dir = temp_dir("recover-kill9");
    let host = FakeHost::default();
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let _applied = apply_ok(&dir, &host, coordinator);
    host.simulate_kill9();

    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    let outcome = bk.recover(&journal).expect("recover");
    assert_eq!(
        outcome,
        RecoveryOutcome::Cleaned,
        "kernel already removed everything; verification alone proves cleanup"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recover_stops_core_and_converges_to_clean() {
    let dir = temp_dir("recover-stop");
    let host = FakeHost::default();
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let _applied = apply_ok(&dir, &host, coordinator);
    assert!(
        host.has_utun("utun420"),
        "precondition: capture still applied"
    );

    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    let outcome = bk.recover(&journal).expect("recover");
    assert_eq!(
        outcome,
        RecoveryOutcome::Cleaned,
        "recover must release the owned capture (stop core) then verify clean"
    );
    assert!(!host.has_utun("utun420"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recover_never_enables_capture() {
    let dir = temp_dir("recover-noop");
    let host = FakeHost::default();
    let coordinator = FakeCoreCoordinator::new(host.clone());
    let _ = apply_ok(&dir, &host, coordinator);

    let mut bk = backend(&dir, host.clone(), FakeCoreCoordinator::new(host.clone()));
    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    bk.recover(&journal).expect("recover");

    let journal = TunJournal::load(&journal_path(&dir))
        .unwrap()
        .expect("journal");
    assert_ne!(
        journal.state,
        JournalState::Applied,
        "recovery never re-enables capture"
    );
    let _ = fs::remove_dir_all(&dir);
}

// --- unsupported / factory ---

#[test]
fn unsupported_backend_refuses_every_operation_with_stable_code() {
    let mut backend = UnsupportedTunBackend::new("gate pending");
    let capability = backend.capability();
    assert!(!capability.supported);
    assert_eq!(capability.reason.as_deref(), Some("gate pending"));
    assert!(!capability.ipv4 && !capability.ipv6 && !capability.dns_hijack);

    let err = backend.prepare(&mac_config()).expect_err("prepare");
    assert_eq!(err.code, ErrorCode::TunNotSupported);
    let err = backend
        .apply(&PreparedTun {
            config: mac_config(),
        })
        .expect_err("apply");
    assert_eq!(err.code, ErrorCode::TunNotSupported);
    let err = backend
        .verify(&AppliedTun {
            interface_name: None,
            interface_id: None,
            addresses: vec![],
            routes: vec![],
            expected_addresses: vec![],
            expected_routes: vec![],
            dns_before: None,
            dns_after: None,
            core_pid: None,
        })
        .expect_err("verify");
    assert_eq!(err.code, ErrorCode::TunNotSupported);
    let err = backend
        .restore(&AppliedTun {
            interface_name: None,
            interface_id: None,
            addresses: vec![],
            routes: vec![],
            expected_addresses: vec![],
            expected_routes: vec![],
            dns_before: None,
            dns_after: None,
            core_pid: None,
        })
        .expect_err("restore");
    assert_eq!(err.code, ErrorCode::TunNotSupported);
}

#[test]
fn create_backend_capability_matches_the_platform_gate() {
    let backend = create_backend(
        OWNER,
        PathBuf::from("/tmp/ice-box-test-config.json"),
        None,
        PathBuf::from("/tmp/ice-box-test.log"),
    );
    let capability = backend.capability();
    #[cfg(target_os = "macos")]
    {
        assert!(capability.supported, "macos_tun_ready: gate green");
        assert!(
            capability.dns_hijack,
            "the elevated coordinator can run networksetup for dns_hijack"
        );
    }
    #[cfg(target_os = "windows")]
    {
        assert!(
            capability.supported,
            "windows_tun_ready: gate green (pinned core)"
        );
        assert!(
            capability.dns_hijack,
            "the elevated coordinator can run netsh for dns_hijack"
        );
    }
    #[cfg(target_os = "linux")]
    {
        assert!(capability.supported, "linux_tun_ready: gate green");
        assert!(
            capability.dns_hijack,
            "the elevated coordinator can manage Linux DNS for dns_hijack"
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        assert!(
            !capability.supported,
            "platform gate pending/failed: fail closed"
        );
        assert!(capability.reason.is_some());
    }
}

#[test]
fn ifindex_mismatch_treats_reused_utun_name_as_foreign_in_verify_and_restore() {
    let dir = temp_dir("ifindex-foreign");
    let host = FakeHost::default();
    host.state
        .lock()
        .unwrap()
        .ifindices
        .replace(HashMap::from([("utun420".to_string(), 21)]));
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let mut coordinator = FakeCoreCoordinator::new(host.clone());
    coordinator.remove_on_stop = false;
    let mut bk = backend(&dir, host.clone(), coordinator);
    let prepared = bk.prepare(&mac_config()).expect("prepare");
    let applied = bk.apply(&prepared).expect("apply");
    assert_eq!(applied.interface_id.as_deref(), Some("ifindex:21"));
    assert!(bk.verify(&applied).expect("verify").all_ok());

    // Simulate our utun dying and an unrelated VPN recreating `utun420` with a new ifindex.
    host.state
        .lock()
        .unwrap()
        .ifindices
        .as_mut()
        .unwrap()
        .insert("utun420".to_string(), 25);

    let health = bk.verify(&applied).expect("verify");
    assert!(!health.interface_up);
    assert!(!health.addresses_present);
    assert!(!health.routes_owned);
    assert!(
        health.nothing_owned,
        "foreign interface reusing utun420 must not look owned: {health:?}"
    );

    bk.restore(&applied)
        .expect("restore must not block on foreign utun with different ifindex");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recover_catches_unrestored_dns_and_handles_deleted_service() {
    // Part 1: silent no-op DNS restore must be caught by post-restore verify.
    let dir = temp_dir("recover-unrestored-dns");
    let host = FakeHost::default();
    host.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir);
    write_tun_config(&dir, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator = FakeCoreCoordinator::new(host.clone());
    let mut bk = backend(&dir, host.clone(), coordinator);
    let mut config = mac_config();
    with_public_dns(&mut config, FALLBACK_DNS);
    let prepared = bk.prepare(&config).expect("prepare");
    let _applied = bk.apply(&prepared).expect("apply");

    let mut noop_coord = FakeCoreCoordinator::new(host.clone());
    noop_coord.noop_set_dns = true;
    let mut bk_recover = backend(&dir, host.clone(), noop_coord);
    let journal = TunJournal::load(&journal_path(&dir)).unwrap().unwrap();
    let outcome = bk_recover.recover(&journal).expect("recover");
    assert_eq!(
        outcome,
        RecoveryOutcome::RecoveryRequired,
        "post-restore verify must inspect original applied snapshot and catch unrestored DNS"
    );
    let _ = fs::remove_dir_all(&dir);

    // Part 2: deleted network service recovers cleanly without blanking verify.
    let dir2 = temp_dir("recover-deleted-service");
    let host2 = FakeHost::default();
    host2.set_dns("Wi-Fi", vec!["192.168.5.1".into()]);
    seed_preparing_journal(&dir2);
    write_tun_config(&dir2, &["10.0.0.1/30", "fdfe:dcba:9876::1/126"]);

    let coordinator2 = FakeCoreCoordinator::new(host2.clone());
    let mut bk2 = backend(&dir2, host2.clone(), coordinator2);
    let mut config2 = mac_config();
    with_public_dns(&mut config2, FALLBACK_DNS);
    let prepared2 = bk2.prepare(&config2).expect("prepare");
    let _applied2 = bk2.apply(&prepared2).expect("apply");

    host2.fail_dns_probe("Wi-Fi is not a recognized network service");
    host2
        .state
        .lock()
        .unwrap()
        .deleted_services
        .push("Wi-Fi".into());
    let journal2 = TunJournal::load(&journal_path(&dir2)).unwrap().unwrap();
    let outcome2 = bk2.recover(&journal2).expect("recover");
    assert_eq!(outcome2, RecoveryOutcome::Cleaned);
    let _ = fs::remove_dir_all(&dir2);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "live host reads; run manually on a real macOS host"]
fn live_process_host_reads_match_a_real_host() {
    let host = ProcessMacOsHost;
    let names = host.list_interface_names().expect("ifconfig -l");
    assert!(names.iter().any(|name| name.starts_with("lo0")));
    let lo0 = host.interface_state("lo0").expect("ifconfig lo0");
    assert!(lo0.is_some(), "lo0 always exists");
    let loopback_route = host.route_interface("127.0.0.1").expect("route get");
    assert_eq!(loopback_route.as_deref(), Some("lo0"));
}
