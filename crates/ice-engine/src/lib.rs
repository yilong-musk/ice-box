// SPDX-License-Identifier: GPL-3.0-or-later

//! Cross-platform sing-box config generation engine facade.
//!
//! Single entry point for the config pipeline: subscription import → normalized
//! profile → final sing-box config. Hosts (currently the Tauri desktop shell)
//! consume this crate instead of reaching into `ice-config` / `ice-subscription`
//! directly, so the engine stays free of desktop-only concerns (process
//! lifecycle and system proxy live in `ice-core` / `ice-proxy-sys`).
//!
//! Supported platforms: macOS, Windows, Android, and iOS for config
//! generation. Linux stays diagnostic-only. The crate has no platform
//! dependencies, so a mobile host can embed libbox beside it.

pub use ice_config::{
    build_direct_only_config, build_mobile_config, build_runtime_config, clash_mode_name,
    config_to_pretty_json, minimal_dns_block, redact_config_str, rule_type_of, tun_gate_for,
    tun_reserved_rules, validate_config_for_intent, validate_template, AppSettings, BuildInput,
    CaptureIntent, ConfigError, GroupSelections, HostPlatform, LocalTemplate, NormalizedOutbound,
    NormalizedProfile, NormalizedRoute, ProxyMode, RuleOverrides, RuntimeConfig, TunGate,
    TunSettings, RULE_TYPE_KEYS,
};
pub use ice_subscription::{
    active_subscription, classify_provider_lines, detect_format, drop_ineffective_rules,
    list_profile_outbounds, load_active_profile, load_index, maybe_decode_base64,
    normalize_raw_body, parse_clash_profile, parse_profile, parse_singbox, parse_singbox_profile,
    parse_subscription, prune_rule_set_cache, read_index, read_profile, read_rule_set_cache_meta,
    recover_subscription_dirs, redact_subscription_url_for_log, redact_subscription_url_for_ui,
    remove_subscription, resolve_selected_tag, rule_set_statuses, set_active, set_auto_update,
    set_enabled, subscription_share_text, write_subscription_error, write_subscription_success,
    AutoUpdateInterval, ClassifiedProviderLine, DefaultFetcher, DirectFetcher, FetchResponse,
    HttpFetcher, MemorySubscriptionManager, MockFetchMode, MockFetcher, ProfileCache,
    ProviderInfoRole, RuleSetCacheMeta, RuleSetRefresh, RuleSetRefreshMode, RuleSetRefreshReport,
    RuleSetStatus, SubscriptionError, SubscriptionFormat, SubscriptionIndex, SubscriptionManager,
    SubscriptionMeta, SubscriptionPaths, SubscriptionProxy, SubscriptionShareKind,
    SubscriptionSource, RULE_SET_CACHE_MAX_IDLE,
};
pub use ice_types::{AppError, UiMessage, ENGINE_COMPAT_CORE_VERSION};

use std::path::PathBuf;

/// Compile-time host mapped onto [`HostPlatform`]. Lives here (not in
/// `ice-config` / `ice-subscription`) so those crates stay target-agnostic.
pub fn host_platform() -> HostPlatform {
    if cfg!(target_os = "macos") {
        HostPlatform::MacOs
    } else if cfg!(target_os = "windows") {
        HostPlatform::Windows
    } else if cfg!(target_os = "ios") {
        HostPlatform::Ios
    } else if cfg!(target_os = "android") {
        HostPlatform::Android
    } else {
        HostPlatform::Linux
    }
}

pub fn tun_gate() -> TunGate {
    tun_gate_for(host_platform())
}

/// Unified engine error: config build or subscription parse failures.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("config: {0}")]
    Config(#[from] ConfigError),
    #[error("subscription: {0}")]
    Subscription(#[from] SubscriptionError),
}

impl From<EngineError> for AppError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::Config(e) => e.into(),
            EngineError::Subscription(e) => e.into(),
        }
    }
}

/// Detect + parse a raw subscription body (base64 wrapper, Clash YAML, or
/// sing-box JSON) into a normalized profile for the compile-time host.
pub fn import_subscription(
    raw: &str,
) -> Result<(SubscriptionFormat, NormalizedProfile), EngineError> {
    import_subscription_for(raw, host_platform())
}

pub fn import_subscription_for(
    raw: &str,
    platform: HostPlatform,
) -> Result<(SubscriptionFormat, NormalizedProfile), EngineError> {
    Ok(normalize_raw_body(raw, platform)?)
}

/// `input` must already be validated.
pub fn build_config(input: &BuildInput) -> Result<RuntimeConfig, EngineError> {
    Ok(build_runtime_config(input)?)
}

/// One-shot pipeline: raw subscription body → final config as pretty JSON.
///
/// `geoip_rule_set_dir` points at bundled `geoip-{code}.srs` rule-set files;
/// GEOIP rules without a matching file are dropped at build time.
/// `capture_intent` is supplied explicitly by the caller and never inferred
/// from `tun.enabled` alone (`docs/tun.md`).
pub fn subscription_to_config(
    raw: &str,
    template: LocalTemplate,
    geoip_rule_set_dir: Option<PathBuf>,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
) -> Result<String, EngineError> {
    let (_, mut profile) = normalize_raw_body(raw, platform)?;
    drop_ineffective_rules(&mut profile);
    let input = BuildInput {
        template,
        profile: std::sync::Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent,
        tun_exclude_package: None,
        shared_root: None,
        platform,
    };
    let config = build_runtime_config(&input)?;
    Ok(config_to_pretty_json(&config)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASH_FIXTURE: &str = r#"
proxies:
  - name: server1
    type: ss
    server: 127.0.0.1
    port: 8388
    cipher: aes-128-gcm
    password: secret
  - name: server2
    type: vmess
    server: 127.0.0.1
    port: 8443
    uuid: 3f2e0f9a-1c5b-4e7a-9d6b-8a1c2d3e4f50
    alterId: 0
    cipher: auto
"#;

    #[test]
    fn import_clash_subscription_into_profile() {
        let (format, profile) = import_subscription(CLASH_FIXTURE).expect("import");
        assert_eq!(format, SubscriptionFormat::Clash);
        assert_eq!(profile.nodes.len(), 2);
    }

    #[test]
    fn subscription_to_config_produces_usable_json() {
        let json = subscription_to_config(
            CLASH_FIXTURE,
            LocalTemplate::default(),
            None,
            CaptureIntent::Diagnostic,
            HostPlatform::MacOs,
        )
        .expect("pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        let outbounds = value["outbounds"].as_array().expect("outbounds");
        let tags: Vec<&str> = outbounds.iter().filter_map(|o| o["tag"].as_str()).collect();
        assert!(tags.contains(&"server1"));
        assert!(tags.contains(&"server2"));
        assert_eq!(value["inbounds"][0]["type"], "mixed");
        assert_eq!(value["inbounds"][0]["listen_port"], 17890);
    }
    #[test]
    fn uri_list_subscription_through_full_pipeline() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read_to_string(
            manifest
                .join("../..")
                .join("configs/examples/subscription-uri-list.txt"),
        )
        .expect("fixture");
        let json = subscription_to_config(
            &raw,
            LocalTemplate::default(),
            None,
            CaptureIntent::Diagnostic,
            HostPlatform::MacOs,
        )
        .expect("pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        let outbounds = value["outbounds"].as_array().expect("outbounds");
        let types: Vec<&str> = outbounds
            .iter()
            .filter_map(|o| o["type"].as_str())
            .collect();
        for t in [
            "vless",
            "hysteria2",
            "hysteria",
            "trojan",
            "vmess",
            "tuic",
            "shadowsocks",
            "socks",
            "http",
        ] {
            assert!(types.contains(&t), "missing outbound type {t}");
        }
        let endpoints = value["endpoints"].as_array().expect("wireguard endpoint");
        assert_eq!(endpoints[0]["type"], "wireguard");
        assert!(endpoints[0].get("local_address").is_none());
        assert_eq!(
            endpoints[0]["peers"][0]["public_key"],
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="
        );
        let tags: Vec<&str> = outbounds.iter().filter_map(|o| o["tag"].as_str()).collect();
        assert!(tags.contains(&"AP-01|900 GB"));
        let reality = outbounds
            .iter()
            .find(|o| o["tls"]["reality"]["enabled"] == true)
            .expect("reality outbound");
        assert_eq!(
            reality["tls"]["reality"]["public_key"],
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI"
        );
        assert_eq!(
            value["route"]["final"], "proxy",
            "flat profiles route via the injected selector"
        );
        // A share-link body injects no regional split. DNS falls back to the
        // minimal block.
        let rules = value["route"]["rules"].as_array();
        assert!(rules.is_none_or(|rules| {
            rules.iter().all(|rule| {
                rule.get("geosite").is_none()
                    && rule.get("geoip").is_none()
                    && rule["rule_set"].as_array().is_none_or(|sets| {
                        sets.iter()
                            .all(|set| set != "geosite-cn" && set != "geoip-cn")
                    })
            })
        }));
        assert_eq!(value["dns"]["final"], "local");
        assert_eq!(value["route"]["default_domain_resolver"], "local");
    }

    #[test]
    fn clash_geosite_rule_resolves_to_a_local_rule_set_file() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read_to_string(
            manifest
                .join("../..")
                .join("configs/examples/subscription-clash-rules-min.yaml"),
        )
        .expect("fixture");
        let rule_set_dir = std::env::temp_dir().join(format!(
            "ice-box-geosite-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&rule_set_dir).unwrap();
        std::fs::write(rule_set_dir.join("geosite-netflix.srs"), b"srs").unwrap();
        let json = subscription_to_config(
            &raw,
            LocalTemplate::default(),
            Some(rule_set_dir.clone()),
            CaptureIntent::Diagnostic,
            HostPlatform::MacOs,
        )
        .expect("pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        let rules = value["route"]["rules"].as_array().expect("rules");
        assert!(
            rules
                .iter()
                .any(|r| r["rule_set"] == serde_json::json!(["geosite-netflix"])
                    && r["outbound"] == "Proxies"),
            "GEOSITE,netflix must survive as a rule-set rule: {rules:?}"
        );
        let sets = value["route"]["rule_set"].as_array().expect("rule sets");
        let set = sets
            .iter()
            .find(|s| s["tag"] == "geosite-netflix")
            .expect("bundled geosite set");
        assert_eq!(set["type"], "local");
        assert_eq!(
            set["path"],
            serde_json::Value::String(
                rule_set_dir
                    .join("geosite-netflix.srs")
                    .to_string_lossy()
                    .into()
            )
        );
        let _ = std::fs::remove_dir_all(&rule_set_dir);
    }

    #[test]
    fn panel_singbox_rule_sets_resolve_to_bundled_files() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read_to_string(
            manifest
                .join("../..")
                .join("configs/examples/subscription-singbox-panel.json"),
        )
        .expect("fixture");
        let rule_set_dir = std::env::temp_dir().join(format!(
            "ice-box-panel-rs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&rule_set_dir).unwrap();
        for name in [
            "geosite-us.srs",
            "geosite-category-ads-all.srs",
            "geoip-us.srs",
        ] {
            std::fs::write(rule_set_dir.join(name), b"srs").unwrap();
        }
        let json = subscription_to_config(
            &raw,
            LocalTemplate::default(),
            Some(rule_set_dir.clone()),
            CaptureIntent::Diagnostic,
            HostPlatform::Windows,
        )
        .expect("pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        let sets = value["route"]["rule_set"].as_array().expect("rule sets");
        for (tag, file) in [
            ("geosite-us", "geosite-us.srs"),
            ("geosite-category-ads-all", "geosite-category-ads-all.srs"),
            ("geoip-us", "geoip-us.srs"),
        ] {
            let set = sets
                .iter()
                .find(|s| s["tag"] == tag)
                .unwrap_or_else(|| panic!("{tag}: {sets:?}"));
            assert_eq!(set["type"], "local");
            assert_eq!(
                set["path"],
                serde_json::Value::String(rule_set_dir.join(file).to_string_lossy().into())
            );
        }
        let rules = value["route"]["rules"].as_array().expect("rules");
        assert!(rules.iter().any(|r| {
            r["rule_set"] == serde_json::json!(["geosite-us", "geoip-us"])
                && r["outbound"] == "direct"
        }));
        assert!(rules.iter().any(|r| {
            r["rule_set"] == serde_json::json!(["geosite-category-ads-all"])
                && r["action"] == "reject"
        }));
        // The builder owns sniff and DNS hijack (none in this capture shape);
        // the panel's copies are not emitted.
        assert!(
            rules
                .iter()
                .all(|r| r["action"] != "sniff" && r["action"] != "hijack-dns"),
            "{rules:?}"
        );
        // No `final` in the fixture: the first outbound, the panel selector, is kept.
        assert_eq!(value["route"]["final"], "main");
        // The fixture's legacy DNS servers are dropped. This is a system-proxy
        // build, so Windows keeps the OS resolver instead of the DoT shape.
        assert_eq!(value["dns"]["final"], "local");
        assert_eq!(value["route"]["default_domain_resolver"], "local");
        let _ = std::fs::remove_dir_all(&rule_set_dir);
    }

    #[test]
    fn uri_list_windows_system_proxy_pipeline_uses_the_os_resolver() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let raw = std::fs::read_to_string(
            manifest
                .join("../..")
                .join("configs/examples/subscription-uri-list.txt"),
        )
        .expect("fixture");
        let json = subscription_to_config(
            &raw,
            LocalTemplate::default(),
            None,
            CaptureIntent::Diagnostic,
            HostPlatform::Windows,
        )
        .expect("pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        // No subscription DNS, and no TUN peer: the OS resolver answers instead
        // of a public DoT pair that a filtered network may strand.
        assert_eq!(value["dns"]["final"], "local");
        assert_eq!(value["route"]["default_domain_resolver"], "local");
        let servers = value["dns"]["servers"].as_array().expect("dns servers");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["type"], "local");
        assert!(servers.iter().all(|s| s.get("detour").is_none()));
    }

    #[test]
    fn subscription_to_config_honors_tun_intent() {
        let json = subscription_to_config(
            CLASH_FIXTURE,
            LocalTemplate {
                tun: TunSettings {
                    enabled: true,
                    interface_name: Some("utun420".into()),
                    ..TunSettings::default()
                },
                ..LocalTemplate::default()
            },
            None,
            CaptureIntent::Tun,
            HostPlatform::MacOs,
        )
        .expect("tun pipeline");
        let value: serde_json::Value = serde_json::from_str(&json).expect("json");
        validate_config_for_intent(&value, CaptureIntent::Tun).expect("intent structural check");
        assert_eq!(value["inbounds"][1]["type"], "tun");
        assert_eq!(value["inbounds"][1]["tag"], "tun-in");
        assert_eq!(value["route"]["rules"][0]["process_name"][0], "ice-box");
        assert_eq!(value["route"]["rules"][1]["action"], "hijack-dns");
    }

    #[test]
    fn subscription_to_config_accepts_linux_tun_intent() {
        let built = subscription_to_config(
            CLASH_FIXTURE,
            LocalTemplate {
                tun: TunSettings {
                    enabled: true,
                    interface_name: Some("icebox0".into()),
                    ..TunSettings::default()
                },
                ..LocalTemplate::default()
            },
            None,
            CaptureIntent::Tun,
            HostPlatform::Linux,
        )
        .expect("linux tun gate is green");
        let parsed: serde_json::Value = serde_json::from_str(&built).expect("valid config json");
        let tun = parsed["inbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["type"] == "tun")
            .expect("tun inbound");
        assert_eq!(tun["interface_name"], "icebox0");
    }

    #[test]
    fn engine_exposes_tun_gate_for_preflight() {
        assert!(tun_gate_for(HostPlatform::MacOs).ready);
        assert!(tun_gate_for(HostPlatform::Windows).ready);
        assert!(tun_gate_for(HostPlatform::Linux).ready);
        assert!(tun_gate_for(HostPlatform::Android).ready);
        assert!(tun_gate_for(HostPlatform::Ios).ready);
        let gate: TunGate = tun_gate();
        assert_eq!(gate.ready, host_platform().tun_ready());
    }

    #[test]
    fn built_config_emits_clash_mode_rules_and_default_mode() {
        let value = build_config(&BuildInput {
            template: LocalTemplate {
                proxy_mode: ProxyMode::Global,
                ..LocalTemplate::default()
            },
            profile: std::sync::Arc::new(NormalizedProfile::from_nodes_only(vec![
                NormalizedOutbound {
                    tag: "n1".into(),
                    outbound: std::sync::Arc::new(serde_json::json!({
                        "type": "socks",
                        "tag": "n1",
                        "server": "127.0.0.1",
                        "server_port": 1080
                    })),
                },
            ])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Diagnostic,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        })
        .expect("build")
        .to_json_value()
        .expect("json");
        let first = &value["route"]["rules"][0];
        assert_eq!(first["clash_mode"], "global");
        assert_eq!(first["outbound"], "proxy");
        assert_eq!(value["experimental"]["clash_api"]["default_mode"], "Global");
        assert_eq!(
            value["experimental"]["clash_api"]["secret"],
            ice_types::EXAMPLE_CLASH_API_SECRET
        );
        assert!(
            value["experimental"]["clash_api"]
                .get("mode_list")
                .is_none(),
            "mode_list must not be emitted (rejected by pinned sing-box 1.14.7)"
        );
    }

    #[test]
    fn unknown_format_is_rejected() {
        let err = import_subscription("not a subscription").expect_err("unknown");
        assert!(matches!(
            err,
            EngineError::Subscription(SubscriptionError::UnknownFormat)
        ));
    }

    #[test]
    fn config_errors_are_surfaced_as_engine_errors() {
        let err = build_config(&BuildInput {
            template: LocalTemplate::default(),
            profile: std::sync::Arc::new(NormalizedProfile::from_nodes_only(vec![])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Diagnostic,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        })
        .expect_err("empty profile");
        assert!(matches!(
            err,
            EngineError::Config(ConfigError::EmptyOutbounds)
        ));
    }

    #[test]
    fn compat_core_version_matches_vendor_pin() {
        let pinned = include_str!("../../../third_party/sing-box/VERSION").trim();
        assert_eq!(ENGINE_COMPAT_CORE_VERSION, pinned);
    }
}
