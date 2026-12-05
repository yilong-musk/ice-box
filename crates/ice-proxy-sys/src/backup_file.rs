// SPDX-License-Identifier: GPL-3.0-or-later

//! On-disk `proxy-backup.json` and crash-recovery restore.

use std::path::Path;

use ice_config::write_json_atomic;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{ProxyBackup, ProxyEndpoints, ProxySysError, SystemProxy};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProxyBackupFile {
    pub applied: bool,
    /// True while `apply()` is in flight or was interrupted before `applied` was persisted.
    /// Crash recovery restores from `backup` when this is set.
    #[serde(default)]
    pub pending_apply: bool,
    /// RFC 3339 timestamp on disk; the stored JSON shape is unchanged.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub applied_at: Option<OffsetDateTime>,
    pub endpoints: ProxyEndpoints,
    pub backup: ProxyBackup,
}

impl ProxyBackupFile {
    pub fn load(path: &Path) -> Result<Self, ProxySysError> {
        let raw = std::fs::read_to_string(path).map_err(ProxySysError::Io)?;
        let file: Self = serde_json::from_str(&raw)?;
        Ok(file)
    }

    pub fn save(&self, path: &Path) -> Result<(), ProxySysError> {
        write_json_atomic(path, self).map_err(|e| ProxySysError::Other(e.into()))?;
        Ok(())
    }
}

/// On-disk interpretation of `proxy-backup.json` (PROXY-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskProxyState {
    /// Valid file with `applied` and not `pending_apply`.
    Applied,
    /// Valid file with `pending_apply` set (interrupted apply; still owns
    /// recovery/exclusivity, but must not short-circuit live-applied checks).
    PendingApply,
    /// Missing file, or valid file that is neither applied nor pending.
    NotApplied,
    /// File exists and is unreadable or unparseable.
    /// Must not be treated as "off".
    Unknown,
}

/// Whether on-disk backup indicates system proxy is fully applied (not pending).
pub fn is_proxy_applied_on_disk(backup_path: &Path) -> bool {
    disk_proxy_state(backup_path) == DiskProxyState::Applied
}

/// `Applied`, `PendingApply`, or `Unknown` — fail-closed ownership for TUN exclusivity / restore.
pub fn proxy_backup_indicates_ownership(backup_path: &Path) -> bool {
    !matches!(disk_proxy_state(backup_path), DiskProxyState::NotApplied)
}

pub fn disk_proxy_state(backup_path: &Path) -> DiskProxyState {
    if !backup_path.exists() {
        return DiskProxyState::NotApplied;
    }
    match ProxyBackupFile::load(backup_path) {
        Ok(record) if record.applied && !record.pending_apply => DiskProxyState::Applied,
        Ok(record) if record.pending_apply => DiskProxyState::PendingApply,
        Ok(_) => DiskProxyState::NotApplied,
        Err(_) => DiskProxyState::Unknown,
    }
}

/// Whether ice-box has applied system proxy both on disk and in the OS snapshot.
pub fn is_proxy_live_applied(
    proxy: &dyn SystemProxy,
    backup_path: &Path,
    endpoints: &ProxyEndpoints,
) -> bool {
    match disk_proxy_state(backup_path) {
        DiskProxyState::NotApplied | DiskProxyState::PendingApply => false,
        DiskProxyState::Unknown => proxy.live_matches_endpoints(endpoints).unwrap_or(false),
        DiskProxyState::Applied => {
            let Ok(record) = ProxyBackupFile::load(backup_path) else {
                return proxy.live_matches_endpoints(endpoints).unwrap_or(false);
            };
            proxy
                .live_matches_applied(&record, endpoints)
                .unwrap_or(false)
        }
    }
}

pub(crate) fn proxy_backup_matches(
    record: &ProxyBackupFile,
    current: &ProxyBackup,
    endpoints: &ProxyEndpoints,
) -> bool {
    if !current.enabled {
        return false;
    }
    // macOS-style per-service state: every service that existed at apply time must still
    // route through our endpoints; services enabled later (or their foreign proxies) are
    // not ice-box's concern and must not shadow a correct apply.
    let expected: std::collections::HashSet<String> = record
        .backup
        .extra
        .get("services")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(service_name).collect())
        .unwrap_or_default();
    let current_services: Vec<&serde_json::Value> = current
        .extra
        .get("services")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    if !expected.is_empty() && !current_services.is_empty() {
        for svc in current_services {
            let Some(name) = service_name(svc) else {
                continue;
            };
            if !expected.contains(&name) {
                continue;
            }
            if !service_matches_endpoints(svc, endpoints) {
                return false;
            }
        }
        return true;
    }
    proxy_backup_matches_endpoints(current, endpoints)
}

fn service_name(service: &serde_json::Value) -> Option<String> {
    service
        .get("name")
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// One applied service routes through our endpoints when all proxy kinds we set are
/// enabled at our host:port.
fn service_matches_endpoints(service: &serde_json::Value, expected: &ProxyEndpoints) -> bool {
    let matches = |state: &serde_json::Value, host: &str, port: u16| {
        if !state
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return false;
        }
        let server = state.get("server").and_then(|v| v.as_str()).unwrap_or("");
        let state_port = state.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
        normalize_proxy_host(server) == normalize_proxy_host(host) && state_port == u64::from(port)
    };
    if !service
        .get("web")
        .is_some_and(|s| matches(s, &expected.http_host, expected.http_port))
        || !service
            .get("secure_web")
            .is_some_and(|s| matches(s, &expected.http_host, expected.http_port))
    {
        return false;
    }
    match (&expected.socks_host, expected.socks_port) {
        (Some(host), Some(port)) => service.get("socks").is_some_and(|s| matches(s, host, port)),
        _ => true,
    }
}

fn normalize_proxy_host(host: &str) -> String {
    let host = host.trim().trim_matches(|c| c == '[' || c == ']');
    if host.eq_ignore_ascii_case("localhost") {
        return "127.0.0.1".into();
    }
    host.to_ascii_lowercase()
}

fn parse_host_port(raw: &str) -> Option<(String, u16)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('[') {
        let end = raw.find(']')?;
        let host = raw[1..end].to_string();
        let rest = raw.get(end + 1..)?.strip_prefix(':')?;
        let port = rest.parse().ok()?;
        return Some((host, port));
    }
    let (host, port_str) = raw.rsplit_once(':')?;
    let port = port_str.parse().ok()?;
    Some((host.to_string(), port))
}

fn proxy_endpoint_matches(actual: Option<&str>, expected_host: &str, expected_port: u16) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    let Some((host, port)) = parse_host_port(actual) else {
        return false;
    };
    normalize_proxy_host(&host) == normalize_proxy_host(expected_host) && port == expected_port
}

pub(crate) fn proxy_backup_matches_endpoints(
    backup: &ProxyBackup,
    expected: &ProxyEndpoints,
) -> bool {
    if !backup.enabled {
        return false;
    }
    if !proxy_endpoint_matches(
        backup.http.as_deref(),
        &expected.http_host,
        expected.http_port,
    ) {
        return false;
    }
    if let Some(https) = backup.https.as_deref() {
        if !proxy_endpoint_matches(Some(https), &expected.http_host, expected.http_port) {
            return false;
        }
    }
    match (&expected.socks_host, expected.socks_port) {
        (Some(host), Some(port)) => proxy_endpoint_matches(backup.socks.as_deref(), host, port),
        // No expected SOCKS means the apply did not publish one. A leftover
        // `socks=` (older Windows applies) must not count as still live, or
        // Chromium keeps sending wss:// through SOCKS4.
        _ => backup.socks.is_none(),
    }
}

/// Lenient ownership probe for corrupt-backup recovery.
///
/// Unlike [`proxy_backup_matches_endpoints`], a leftover `socks=` entry is
/// tolerated when it still points at our mixed endpoint: newer Windows
/// applies no longer publish one, but a corrupt backup with an older-format
/// live state must still be reclaimed (and cleared) instead of being left
/// behind. A `socks=` pointing elsewhere still fails closed.
fn proxy_backup_matches_endpoints_lenient(backup: &ProxyBackup, expected: &ProxyEndpoints) -> bool {
    if !backup.enabled {
        return false;
    }
    if !proxy_endpoint_matches(
        backup.http.as_deref(),
        &expected.http_host,
        expected.http_port,
    ) {
        return false;
    }
    if let Some(https) = backup.https.as_deref() {
        if !proxy_endpoint_matches(Some(https), &expected.http_host, expected.http_port) {
            return false;
        }
    }
    match backup.socks.as_deref() {
        None => true,
        Some(socks) => proxy_endpoint_matches(Some(socks), &expected.http_host, expected.http_port),
    }
}

/// If `proxy-backup.json` exists with `applied == true`, call `restore` once,
/// then set `applied = false` and keep the file. Never calls `apply`.
///
/// Result of [`recover_if_applied_hinted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoverOutcome {
    None,
    Restored,
    RestoredFromCorrupt,
}

impl RecoverOutcome {
    pub fn restored(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// A corrupt file is `Unknown`: probe live state and, when it still looks like
/// ice-box's proxy, restore to defaults and replace the file. Without endpoints,
/// a live enabled proxy is never treated as ours (PROXY-1).
///
/// Returns `true` when a restore was performed.
pub fn recover_if_applied(
    backup_path: &Path,
    proxy: &dyn SystemProxy,
) -> Result<bool, ProxySysError> {
    Ok(recover_if_applied_hinted(backup_path, proxy, None)?.restored())
}

/// Like [`recover_if_applied`], using `endpoints` to decide whether a corrupt
/// backup still points at this installation.
pub fn recover_if_applied_hinted(
    backup_path: &Path,
    proxy: &dyn SystemProxy,
    endpoints: Option<&ProxyEndpoints>,
) -> Result<RecoverOutcome, ProxySysError> {
    if !backup_path.exists() {
        return Ok(RecoverOutcome::None);
    }

    let mut record = match ProxyBackupFile::load(backup_path) {
        Ok(record) => record,
        Err(_) => return recover_unknown_backup(backup_path, proxy, endpoints),
    };
    if !record.applied && !record.pending_apply {
        return Ok(RecoverOutcome::None);
    }

    proxy.restore(&record.backup)?;
    record.applied = false;
    record.pending_apply = false;
    record.save(backup_path)?;
    Ok(RecoverOutcome::Restored)
}

fn write_clean_not_applied(backup_path: &Path) -> Result<(), ProxySysError> {
    ProxyBackupFile {
        applied: false,
        pending_apply: false,
        applied_at: None,
        endpoints: ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        },
        backup: ProxyBackup::default(),
    }
    .save(backup_path)
}

fn recover_unknown_backup(
    backup_path: &Path,
    proxy: &dyn SystemProxy,
    endpoints: Option<&ProxyEndpoints>,
) -> Result<RecoverOutcome, ProxySysError> {
    let current = proxy.backup()?;
    let ours = match endpoints {
        Some(ep) => current.enabled && proxy_backup_matches_endpoints_lenient(&current, ep),
        None => false,
    };
    if !ours {
        write_clean_not_applied(backup_path)?;
        return Ok(RecoverOutcome::None);
    }
    tracing::warn!(
        path = %backup_path.display(),
        "proxy-backup.json was corrupt; restoring OS proxy to defaults"
    );
    proxy.restore(&ProxyBackup::default())?;
    write_clean_not_applied(backup_path)?;
    Ok(RecoverOutcome::RestoredFromCorrupt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProxyBackup, ProxyEndpoints, ProxySysError, SystemProxy};
    use std::cell::Cell;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Default)]
    struct MockProxy {
        restore_calls: Cell<usize>,
        apply_calls: Cell<usize>,
    }

    impl SystemProxy for MockProxy {
        fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
            Ok(ProxyBackup::default())
        }

        fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
            self.apply_calls.set(self.apply_calls.get() + 1);
            Ok(())
        }

        fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
            self.restore_calls.set(self.restore_calls.get() + 1);
            Ok(())
        }
    }

    fn temp_backup_path(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ice-box-proxy-backup-{label}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        dir.join("proxy-backup.json")
    }

    fn sample_record(applied: bool) -> ProxyBackupFile {
        ProxyBackupFile {
            applied,
            pending_apply: false,
            applied_at: Some(OffsetDateTime::now_utc()),
            endpoints: ProxyEndpoints {
                http_host: "127.0.0.1".into(),
                http_port: 17890,
                socks_host: Some("127.0.0.1".into()),
                socks_port: Some(17890),
            },
            backup: ProxyBackup {
                enabled: false,
                http: None,
                https: None,
                socks: None,
                extra: serde_json::json!({ "service": "Wi-Fi" }),
            },
        }
    }

    #[test]
    fn proxy_backup_file_serde_roundtrip() {
        let record = sample_record(true);
        let json = serde_json::to_value(&record).expect("ser");
        assert_eq!(json["applied"], true);
        assert!(json["applied_at"].is_string());
        assert_eq!(json["endpoints"]["http_port"], 17890);
        assert_eq!(json["backup"]["extra"]["service"], "Wi-Fi");

        let back: ProxyBackupFile = serde_json::from_value(json).expect("de");
        assert!(back.applied);
        assert_eq!(back.endpoints.http_port, 17890);
        assert_eq!(back.backup.extra["service"], "Wi-Fi");

        // Legacy chrono `+00:00` timestamps and omitted `applied_at` must still load.
        let mut legacy = serde_json::to_value(&record).expect("ser");
        legacy["applied_at"] = serde_json::json!("2026-11-17T14:29:12.123456789+00:00");
        let parsed: ProxyBackupFile = serde_json::from_value(legacy).expect("legacy chrono");
        assert!(parsed.applied_at.is_some());
        let mut omitted = serde_json::to_value(&record).expect("ser");
        omitted.as_object_mut().unwrap().remove("applied_at");
        let parsed: ProxyBackupFile = serde_json::from_value(omitted).expect("omitted applied_at");
        assert!(parsed.applied_at.is_none());
    }

    #[test]
    fn is_proxy_applied_on_disk_reflects_flags() {
        let path = temp_backup_path("applied-flag");
        sample_record(true).save(&path).expect("seed");
        assert!(is_proxy_applied_on_disk(&path));

        let pending = ProxyBackupFile {
            applied: false,
            pending_apply: true,
            applied_at: None,
            endpoints: ProxyEndpoints {
                http_host: "127.0.0.1".into(),
                http_port: 17890,
                socks_host: None,
                socks_port: None,
            },
            backup: ProxyBackup::default(),
        };
        pending.save(&path).expect("pending");
        assert!(!is_proxy_applied_on_disk(&path));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn is_proxy_live_applied_requires_os_match() {
        #[derive(Default)]
        struct LiveProxy {
            backup: ProxyBackup,
        }

        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(self.backup.clone())
            }

            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }

            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                Ok(())
            }
        }

        let path = temp_backup_path("live-applied");
        sample_record(true).save(&path).expect("seed");
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let proxy = LiveProxy {
            backup: ProxyBackup {
                enabled: true,
                http: Some("127.0.0.1:17890".into()),
                https: Some("127.0.0.1:17890".into()),
                socks: Some("127.0.0.1:17890".into()),
                extra: serde_json::json!({}),
            },
        };
        assert!(is_proxy_live_applied(&proxy, &path, &endpoints));

        let mismatched = LiveProxy {
            backup: ProxyBackup {
                enabled: true,
                http: Some("10.0.0.1:3128".into()),
                https: None,
                socks: None,
                extra: serde_json::json!({}),
            },
        };
        assert!(!is_proxy_live_applied(&mismatched, &path, &endpoints));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn is_proxy_live_applied_ignores_services_enabled_after_apply() {
        #[derive(Default)]
        struct LiveProxy {
            backup: ProxyBackup,
        }

        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(self.backup.clone())
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                Ok(())
            }
        }

        let path = temp_backup_path("live-services");
        let mut record = sample_record(true);
        record.backup.extra = serde_json::json!({
            "services": [{
                "name": "Wi-Fi",
                "web": {"enabled": false, "server": "", "port": 0},
                "secure_web": {"enabled": false, "server": "", "port": 0},
                "socks": {"enabled": false, "server": "", "port": 0},
                "bypass": []
            }]
        });
        record.save(&path).expect("seed");

        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let state = |server: &str| {
            serde_json::json!({
                "enabled": true,
                "server": server,
                "port": 17890
            })
        };
        let proxy = LiveProxy {
            backup: ProxyBackup {
                enabled: true,
                http: Some("10.0.0.1:3128".into()),
                https: None,
                socks: None,
                extra: serde_json::json!({
                    "services": [
                        {
                            "name": "Wi-Fi",
                            "web": state("127.0.0.1"),
                            "secure_web": state("127.0.0.1"),
                            "socks": state("127.0.0.1"),
                            "bypass": []
                        },
                        {
                            "name": "Ethernet-New",
                            "web": state("10.0.0.1"),
                            "secure_web": state("10.0.0.1"),
                            "socks": state("10.0.0.1"),
                            "bypass": []
                        }
                    ]
                }),
            },
        };
        assert!(
            is_proxy_live_applied(&proxy, &path, &endpoints),
            "foreign proxy on a service enabled after apply must not shadow the apply"
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn is_proxy_live_applied_reports_pending_when_applied_service_tampered() {
        #[derive(Default)]
        struct LiveProxy {
            backup: ProxyBackup,
        }

        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(self.backup.clone())
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                Ok(())
            }
        }

        let path = temp_backup_path("live-tampered");
        let mut record = sample_record(true);
        record.backup.extra = serde_json::json!({
            "services": [{
                "name": "Wi-Fi",
                "web": {"enabled": false, "server": "", "port": 0},
                "secure_web": {"enabled": false, "server": "", "port": 0},
                "socks": {"enabled": false, "server": "", "port": 0},
                "bypass": []
            }]
        });
        record.save(&path).expect("seed");

        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let foreign = |server: &str| {
            serde_json::json!({
                "enabled": true,
                "server": server,
                "port": 17890
            })
        };
        let proxy = LiveProxy {
            backup: ProxyBackup {
                enabled: true,
                http: Some("10.0.0.1:3128".into()),
                https: None,
                socks: None,
                extra: serde_json::json!({
                    "services": [{
                        "name": "Wi-Fi",
                        "web": foreign("10.0.0.1"),
                        "secure_web": foreign("10.0.0.1"),
                        "socks": foreign("10.0.0.1"),
                        "bypass": []
                    }]
                }),
            },
        };
        assert!(
            !is_proxy_live_applied(&proxy, &path, &endpoints),
            "a service we applied to that no longer routes through us means pending"
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn proxy_backup_rejects_host_prefix_and_port_suffix_false_positives() {
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let host_prefix = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.10:7890".into()),
            https: None,
            socks: None,
            extra: serde_json::json!({}),
        };
        assert!(!proxy_backup_matches_endpoints(&host_prefix, &endpoints));

        let port_suffix = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.1:178901".into()),
            https: None,
            socks: None,
            extra: serde_json::json!({}),
        };
        assert!(!proxy_backup_matches_endpoints(&port_suffix, &endpoints));
    }

    /// Multi-protocol WinInet backups expose socks= as `backup.socks`.
    #[test]
    fn windows_style_multi_protocol_backup_matches_with_socks() {
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let backup = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.1:17890".into()),
            https: Some("127.0.0.1:17890".into()),
            socks: Some("127.0.0.1:17890".into()),
            extra: serde_json::json!({}),
        };
        assert!(proxy_backup_matches_endpoints(&backup, &endpoints));
    }

    /// Legacy plain `host:port` applies had no socks=; live-applied must not
    /// require SOCKS when endpoints also omit it.
    #[test]
    fn windows_style_http_only_backup_matches_without_socks() {
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let backup = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.1:17890".into()),
            https: Some("127.0.0.1:17890".into()),
            socks: None,
            extra: serde_json::json!({}),
        };
        assert!(proxy_backup_matches_endpoints(&backup, &endpoints));

        let still_expects_socks = ProxyEndpoints {
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
            ..endpoints.clone()
        };
        assert!(
            !proxy_backup_matches_endpoints(&backup, &still_expects_socks),
            "endpoints that expect SOCKS must not match an HTTP-only snapshot"
        );

        let leftover_socks = ProxyBackup {
            socks: Some("127.0.0.1:17890".into()),
            ..backup
        };
        assert!(
            !proxy_backup_matches_endpoints(&leftover_socks, &endpoints),
            "HTTP-only endpoints must not treat a leftover socks= entry as live"
        );
    }

    /// Recovery probe: an older-format leftover `socks=` that still routes
    /// through our mixed endpoint must be reclaimed, while the strict live
    /// check keeps reporting it as unsynced.
    #[test]
    fn lenient_probe_reclaims_legacy_socks_leftover() {
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let legacy = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.1:17890".into()),
            https: Some("127.0.0.1:17890".into()),
            socks: Some("127.0.0.1:17890".into()),
            extra: serde_json::json!({}),
        };
        assert!(
            proxy_backup_matches_endpoints_lenient(&legacy, &endpoints),
            "legacy leftover socks= still routes through us and must be reclaimed"
        );
        assert!(
            !proxy_backup_matches_endpoints(&legacy, &endpoints),
            "live check stays strict: a leftover socks= is not a sync"
        );

        let current = ProxyBackup {
            socks: None,
            ..legacy
        };
        assert!(proxy_backup_matches_endpoints_lenient(&current, &endpoints));
    }

    /// Recovery probe stays fail-closed: a `socks=` pointing elsewhere (or a
    /// disabled snapshot) is never treated as ours.
    #[test]
    fn lenient_probe_fails_closed_on_foreign_socks_and_disabled() {
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let foreign_socks = ProxyBackup {
            enabled: true,
            http: Some("127.0.0.1:17890".into()),
            https: Some("127.0.0.1:17890".into()),
            socks: Some("10.0.0.1:1080".into()),
            extra: serde_json::json!({}),
        };
        assert!(
            !proxy_backup_matches_endpoints_lenient(&foreign_socks, &endpoints),
            "a socks= pointing elsewhere must fail closed"
        );
        assert!(!proxy_backup_matches_endpoints_lenient(
            &ProxyBackup::default(),
            &endpoints
        ));
    }

    #[test]
    fn applied_true_restores_once_and_clears_flag_keeps_file() {
        let path = temp_backup_path("applied");
        sample_record(true).save(&path).expect("seed");

        let mock = MockProxy::default();
        let did = recover_if_applied(&path, &mock).expect("recover");
        assert!(did);
        assert_eq!(mock.restore_calls.get(), 1);
        assert_eq!(mock.apply_calls.get(), 0);

        assert!(path.exists(), "file must remain for audit");
        let after = ProxyBackupFile::load(&path).expect("reload");
        assert!(!after.applied);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pending_apply_recovery_restores_once() {
        let path = temp_backup_path("pending-recover");
        let record = ProxyBackupFile {
            applied: false,
            pending_apply: true,
            applied_at: None,
            endpoints: ProxyEndpoints {
                http_host: "127.0.0.1".into(),
                http_port: 17890,
                socks_host: None,
                socks_port: None,
            },
            backup: ProxyBackup::default(),
        };
        record.save(&path).expect("seed");

        let mock = MockProxy::default();
        let did = recover_if_applied(&path, &mock).expect("recover");
        assert!(did);
        assert_eq!(mock.restore_calls.get(), 1);

        let after = ProxyBackupFile::load(&path).expect("reload");
        assert!(!after.applied);
        assert!(!after.pending_apply);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn applied_false_does_not_restore_or_apply() {
        let path = temp_backup_path("not-applied");
        sample_record(false).save(&path).expect("seed");

        let mock = MockProxy::default();
        let did = recover_if_applied(&path, &mock).expect("recover");
        assert!(!did);
        assert_eq!(mock.restore_calls.get(), 0);
        assert_eq!(mock.apply_calls.get(), 0);

        let after = ProxyBackupFile::load(&path).expect("reload");
        assert!(!after.applied);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn truncated_backup_is_unknown_and_restore_path_runs() {
        let path = temp_backup_path("truncated");
        fs::write(&path, b"{\"applied\":true").expect("truncate json");
        assert_eq!(disk_proxy_state(&path), DiskProxyState::Unknown);
        assert!(!is_proxy_applied_on_disk(&path));
        assert!(proxy_backup_indicates_ownership(&path));

        struct LiveProxy {
            restore_calls: Cell<usize>,
        }
        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(ProxyBackup {
                    enabled: true,
                    http: Some("127.0.0.1:17890".into()),
                    https: Some("127.0.0.1:17890".into()),
                    socks: Some("127.0.0.1:17890".into()),
                    extra: serde_json::json!({}),
                })
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                self.restore_calls.set(self.restore_calls.get() + 1);
                Ok(())
            }
        }

        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: Some("127.0.0.1".into()),
            socks_port: Some(17890),
        };
        let proxy = LiveProxy {
            restore_calls: Cell::new(0),
        };
        assert!(is_proxy_live_applied(&proxy, &path, &endpoints));
        let did = recover_if_applied_hinted(&path, &proxy, Some(&endpoints)).expect("recover");
        assert_eq!(did, RecoverOutcome::RestoredFromCorrupt);
        assert_eq!(proxy.restore_calls.get(), 1);
        assert_eq!(disk_proxy_state(&path), DiskProxyState::NotApplied);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    /// Corrupt backup + older-format live state (leftover `socks=`) under a
    /// current-config endpoint set (no SOCKS): the live check reports "not
    /// applied", yet crash recovery must still reclaim and clear the state.
    #[test]
    fn corrupt_backup_with_legacy_socks_leftover_is_reclaimed() {
        let path = temp_backup_path("corrupt-legacy-socks");
        fs::write(&path, b"{\"applied\":true").expect("truncate json");
        assert_eq!(disk_proxy_state(&path), DiskProxyState::Unknown);

        struct LiveProxy {
            restore_calls: Cell<usize>,
        }
        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(ProxyBackup {
                    enabled: true,
                    http: Some("127.0.0.1:17890".into()),
                    https: Some("127.0.0.1:17890".into()),
                    socks: Some("127.0.0.1:17890".into()),
                    extra: serde_json::json!({}),
                })
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                self.restore_calls.set(self.restore_calls.get() + 1);
                Ok(())
            }
        }

        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let proxy = LiveProxy {
            restore_calls: Cell::new(0),
        };
        assert!(
            !is_proxy_live_applied(&proxy, &path, &endpoints),
            "live check stays strict about a leftover socks="
        );
        let did = recover_if_applied_hinted(&path, &proxy, Some(&endpoints)).expect("recover");
        assert_eq!(did, RecoverOutcome::RestoredFromCorrupt);
        assert_eq!(proxy.restore_calls.get(), 1);
        assert_eq!(disk_proxy_state(&path), DiskProxyState::NotApplied);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    /// Same corrupt backup with a live proxy pointing elsewhere: recovery
    /// must leave the foreign state untouched (fail closed).
    #[test]
    fn corrupt_backup_with_foreign_proxy_is_not_reclaimed() {
        let path = temp_backup_path("corrupt-foreign-proxy");
        fs::write(&path, b"{\"applied\":true").expect("truncate json");

        struct LiveProxy {
            restore_calls: Cell<usize>,
        }
        impl SystemProxy for LiveProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(ProxyBackup {
                    enabled: true,
                    http: Some("10.0.0.1:3128".into()),
                    https: None,
                    socks: None,
                    extra: serde_json::json!({}),
                })
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                self.restore_calls.set(self.restore_calls.get() + 1);
                Ok(())
            }
        }

        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let proxy = LiveProxy {
            restore_calls: Cell::new(0),
        };
        let did = recover_if_applied_hinted(&path, &proxy, Some(&endpoints)).expect("recover");
        assert_eq!(did, RecoverOutcome::None);
        assert_eq!(proxy.restore_calls.get(), 0);
        assert_eq!(disk_proxy_state(&path), DiskProxyState::NotApplied);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pending_apply_reports_pending_indicates_ownership_and_is_not_live() {
        struct MatchingProxy;
        impl SystemProxy for MatchingProxy {
            fn backup(&self) -> Result<ProxyBackup, ProxySysError> {
                Ok(ProxyBackup {
                    enabled: true,
                    http: Some("127.0.0.1:17890".into()),
                    https: Some("127.0.0.1:17890".into()),
                    socks: None,
                    extra: serde_json::json!({}),
                })
            }
            fn apply(&self, _endpoints: &ProxyEndpoints) -> Result<(), ProxySysError> {
                Ok(())
            }
            fn restore(&self, _backup: &ProxyBackup) -> Result<(), ProxySysError> {
                Ok(())
            }
        }

        let path = temp_backup_path("pending-ownership");
        let endpoints = ProxyEndpoints {
            http_host: "127.0.0.1".into(),
            http_port: 17890,
            socks_host: None,
            socks_port: None,
        };
        let seed = ProxyBackupFile {
            applied: false,
            pending_apply: true,
            applied_at: None,
            endpoints: endpoints.clone(),
            backup: ProxyBackup::default(),
        };
        seed.save(&path).unwrap();
        assert_eq!(disk_proxy_state(&path), DiskProxyState::PendingApply);
        assert!(proxy_backup_indicates_ownership(&path));
        assert!(!is_proxy_applied_on_disk(&path));
        assert!(!is_proxy_live_applied(&MatchingProxy, &path, &endpoints));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
