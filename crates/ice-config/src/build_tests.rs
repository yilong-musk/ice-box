// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::{
    build_input_from_nodes, rule_fingerprint, AppProxyMode, GroupSelections, NormalizedOutbound,
    NormalizedProfile, NormalizedRoute, ProfileParseStats, ProxyMode, RuleOverrides, TunSettings,
};
use serde_json::{json, Value};
use std::fs;
use std::sync::Arc;

fn socks(tag: &str) -> NormalizedOutbound {
    NormalizedOutbound {
        tag: tag.into(),
        outbound: std::sync::Arc::new(json!({
            "type": "socks",
            "tag": tag,
            "server": "127.0.0.1",
            "server_port": 1080
        })),
    }
}

/// Extract the two prepended `clash_mode` rules as (mode, outbound) pairs, in order.
fn clash_rules(cfg: &Value) -> Vec<(&str, &str)> {
    cfg["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            let mode = r.get("clash_mode").and_then(|v| v.as_str())?;
            let outbound = r.get("outbound").and_then(|v| v.as_str())?;
            Some((mode, outbound))
        })
        .collect()
}

#[test]
fn tun_network_cidr_rejects_out_of_range_prefix() {
    assert_eq!(tun_network_cidr("10.0.0.1/0").as_deref(), Some("0.0.0.0/0"));
    assert_eq!(
        tun_network_cidr("10.0.0.1/32").as_deref(),
        Some("10.0.0.1/32")
    );
    assert_eq!(tun_network_cidr("10.0.0.1/33"), None);
    assert_eq!(
        tun_network_cidr("fdfe:dcba:9876::1/128").as_deref(),
        Some("fdfe:dcba:9876::1/128")
    );
    assert_eq!(tun_network_cidr("fdfe:dcba:9876::1/129"), None);
    assert_eq!(
        tun_network_cidr("10.0.0.1/30").as_deref(),
        Some("10.0.0.0/30")
    );
}

#[test]
fn tun_dns_server_is_the_next_ipv4_address() {
    assert_eq!(
        tun_dns_server("10.0.0.1/30").as_deref(),
        Some("10.0.0.2/32")
    );
    assert_eq!(tun_dns_server("10.0.0.1/32"), None);
    assert_eq!(tun_dns_server("fdfe:dcba:9876::1/126"), None);
}

#[test]
fn direct_only_config_has_builtin_outbounds_and_direct_final() {
    let cfg = build_direct_only_config(
        &LocalTemplate::default(),
        CaptureIntent::Diagnostic,
        HostPlatform::MacOs,
    )
    .expect("build");
    let outbounds = cfg["outbounds"].as_array().unwrap();
    let tags: Vec<&str> = outbounds.iter().filter_map(|o| o["tag"].as_str()).collect();
    assert_eq!(tags, ["direct", "block"]);
    assert_eq!(cfg["route"]["final"], "direct");
    assert_eq!(cfg["inbounds"][0]["type"], "mixed");
    assert_eq!(cfg["inbounds"][0]["listen_port"], 17890);
    assert_eq!(
        clash_rules(&cfg),
        [("global", "direct"), ("direct", "direct")],
        "mode switching stays wired; every mode routes direct"
    );
    assert_eq!(cfg["experimental"]["clash_api"]["default_mode"], "Rule");
    assert_eq!(cfg["log"]["level"], "info");
    validate_config(&cfg).expect("generated config must pass CFG-1");
}

#[test]
fn validate_config_rejects_empty_arrays_duplicate_tags_and_bad_refs() {
    let empty = json!({"inbounds": [], "outbounds": [{"type":"direct","tag":"direct"}]});
    let err = validate_config(&empty).unwrap_err();
    assert!(err.to_string().contains("/inbounds"), "{err}");

    let dup = json!({
        "inbounds": [{"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890}],
        "outbounds": [
            {"type":"direct","tag":"x"},
            {"type":"block","tag":"x"}
        ]
    });
    let err = validate_config(&dup).unwrap_err();
    assert!(err.to_string().contains("/outbounds/1/tag"), "{err}");

    let dup_in = json!({
        "inbounds": [
            {"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890},
            {"type":"tun","tag":"in"}
        ],
        "outbounds": [{"type":"direct","tag":"direct"}]
    });
    let err = validate_config(&dup_in).unwrap_err();
    assert!(err.to_string().contains("/inbounds/1/tag"), "{err}");

    let bad_rule = json!({
        "inbounds": [{"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890}],
        "outbounds": [{"type":"direct","tag":"direct"}],
        "route": {"rules": [{"domain_suffix": ["x.com"], "outbound": "ghost"}]}
    });
    let err = validate_config(&bad_rule).unwrap_err();
    assert!(err.to_string().contains("/route/rules/0/outbound"), "{err}");

    let bad_final = json!({
        "inbounds": [{"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890}],
        "outbounds": [{"type":"direct","tag":"direct"}],
        "route": {"final": "missing"}
    });
    let err = validate_config(&bad_final).unwrap_err();
    assert!(err.to_string().contains("/route/final"), "{err}");

    let bad_member = json!({
        "inbounds": [{"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890}],
        "outbounds": [
            {"type":"direct","tag":"direct"},
            {"type":"selector","tag":"proxy","outbounds":["nope"]}
        ]
    });
    let err = validate_config(&bad_member).unwrap_err();
    assert!(
        err.to_string().contains("/outbounds/1/outbounds/0"),
        "{err}"
    );

    let bad_clash = json!({
        "inbounds": [{"type":"mixed","tag":"in","listen":"127.0.0.1","listen_port":17890}],
        "outbounds": [{"type":"direct","tag":"direct"}],
        "experimental": {"clash_api": {"external_controller": "0.0.0.0:19090"}}
    });
    let err = validate_config(&bad_clash).unwrap_err();
    assert!(
        err.to_string()
            .contains("/experimental/clash_api/external_controller"),
        "{err}"
    );
}

#[test]
fn direct_only_config_validates_template() {
    let invalid = LocalTemplate {
        mixed_port: 80,
        ..LocalTemplate::default()
    };
    assert!(
        build_direct_only_config(&invalid, CaptureIntent::Diagnostic, HostPlatform::MacOs).is_err()
    );
}

#[test]
fn selected_tag_missing_falls_back_to_first() {
    let cfg = build_runtime_json(&build_input_from_nodes(
        LocalTemplate::default(),
        vec![socks("a"), socks("b")],
        Some("gone".into()),
    ))
    .expect("build");
    let selector = cfg["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["tag"] == "proxy")
        .unwrap();
    assert_eq!(selector["default"], "a");
}

#[test]
fn group_selection_overrides_selector_default_in_built_config() {
    let profile = NormalizedProfile {
        nodes: vec![socks("a"), socks("b")],
        groups: vec![NormalizedOutbound {
            tag: "Proxies".into(),
            outbound: std::sync::Arc::new(json!({
                "type": "selector",
                "tag": "Proxies",
                "outbounds": ["a", "b"],
                "default": "a",
            })),
        }],
        route: Default::default(),
        dns: None,
        default_outbound: Some("Proxies".into()),
        parse_stats: ProfileParseStats::default(),
    };
    let mut selections = GroupSelections::new();
    selections.insert("Proxies".into(), "b".into());
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: Some("Proxies".into()),
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: selections,
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect("build");
    let group = cfg["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["tag"] == "Proxies")
        .unwrap();
    assert_eq!(group["default"], "b");
}

#[test]
fn port_validation() {
    let t = LocalTemplate {
        mixed_port: 80,
        ..LocalTemplate::default()
    };
    assert!(matches!(
        validate_template(&t),
        Err(ConfigError::Invalid(_))
    ));

    let t = LocalTemplate {
        mixed_port: 19090,
        clash_api_port: 19090,
        ..LocalTemplate::default()
    };
    assert!(matches!(
        validate_template(&t),
        Err(ConfigError::Invalid(_))
    ));

    let err = build_runtime_config(&build_input_from_nodes(
        LocalTemplate {
            mixed_port: 80,
            ..LocalTemplate::default()
        },
        vec![socks("a")],
        None,
    ))
    .expect_err("low port");
    assert!(matches!(err, ConfigError::Invalid(_)));

    let err = build_runtime_config(&build_input_from_nodes(
        LocalTemplate {
            mixed_listen: "192.168.1.1".into(),
            ..LocalTemplate::default()
        },
        vec![socks("a")],
        None,
    ))
    .expect_err("non-loopback mixed");
    assert!(matches!(err, ConfigError::Invalid(_)));

    let err = build_runtime_config(&build_input_from_nodes(
        LocalTemplate {
            clash_api_listen: "0.0.0.0".into(),
            ..LocalTemplate::default()
        },
        vec![socks("a")],
        None,
    ))
    .expect_err("non-loopback clash api");
    assert!(matches!(err, ConfigError::Invalid(_)));

    let err = build_runtime_config(&build_input_from_nodes(
        LocalTemplate {
            clash_api_secret: String::new(),
            ..LocalTemplate::default()
        },
        vec![socks("a")],
        None,
    ))
    .expect_err("empty clash api secret");
    assert!(matches!(err, ConfigError::Invalid(_)));
}

#[test]
fn empty_outbounds() {
    let err = build_runtime_config(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![])),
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
    .expect_err("empty");
    assert!(matches!(err, ConfigError::EmptyOutbounds));
}

#[test]
fn allow_lan_binds_0_0_0_0_and_no_dns_inbound() {
    let cfg = build_runtime_json(&build_input_from_nodes(
        LocalTemplate {
            allow_lan: true,
            ..LocalTemplate::default()
        },
        vec![socks("a")],
        None,
    ))
    .unwrap();

    assert_eq!(cfg["inbounds"][0]["listen"], "0.0.0.0");
    assert_eq!(cfg["inbounds"].as_array().unwrap().len(), 1);
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");
    assert_guard_unchanged(cfg);
}

#[test]
fn dns_listen_key_dropped_without_dns_inbound() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    let mut dns = json!({
        "servers": [{ "type": "local", "tag": "local" }],
        "final": "local",
    });
    dns.as_object_mut().unwrap().insert(
        "__ice_dns_listen".into(),
        json!({ "listen": "127.0.0.1", "listen_port": 7874 }),
    );
    profile.dns = Some(dns);

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .unwrap();

    assert_eq!(cfg["inbounds"].as_array().unwrap().len(), 1);
    assert_eq!(cfg["inbounds"][0]["listen"], "127.0.0.1");
    assert!(
        cfg["dns"].get("__ice_dns_listen").is_none(),
        "internal dns listen key must not leak into runtime config"
    );
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");
}

fn profile_with_geoip(codes: &[&str]) -> NormalizedProfile {
    let nodes = vec![socks("a")];
    let mut profile = NormalizedProfile::from_nodes_only(nodes);
    profile.route.rules = codes
        .iter()
        .map(|c| {
            json!({
                "geoip": [c],
                "outbound": "direct",
            })
        })
        .collect();
    profile
}

#[test]
fn geoip_rules_expand_to_local_rule_sets_when_files_present() {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-geoip-ok-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("geoip-us.srs"), b"srs").unwrap();

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile_with_geoip(&["us"])),
        selected_tag: None,
        geoip_rule_set_dir: Some(dir.clone()),
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();

    let geoip_rule = cfg["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r.get("rule_set").is_some())
        .expect("geoip rule survives behind the clash_mode rules");
    assert_eq!(geoip_rule["rule_set"][0], "geoip-us");
    assert!(
        geoip_rule.get("geoip").is_none(),
        "geoip option must be removed"
    );
    let set = &cfg["route"]["rule_set"][0];
    assert_eq!(set["type"], "local");
    assert_eq!(set["format"], "binary");
    assert_eq!(
        set["path"],
        serde_json::Value::String(dir.join("geoip-us.srs").to_string_lossy().into())
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn geoip_rules_dropped_when_rule_set_file_missing() {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-geoip-missing-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile_with_geoip(&["kz"])),
        selected_tag: None,
        geoip_rule_set_dir: Some(dir.clone()),
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();

    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        2,
        "only the two clash_mode rules survive; the unresolvable geoip rule is dropped"
    );
    assert!(
        rules.iter().all(|r| r.get("rule_set").is_none()),
        "no rule_set references for dropped codes"
    );
    assert!(
        cfg["route"].get("rule_set").is_none(),
        "no rule_set entries for dropped codes"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn temp_rule_set_dir(name: &str, files: &[&str]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    for file in files {
        fs::write(dir.join(file), b"srs").unwrap();
    }
    dir
}

fn build_with_rules(
    dir: &std::path::Path,
    rules: Vec<serde_json::Value>,
    custom: Vec<serde_json::Value>,
) -> serde_json::Value {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = rules;
    let overrides = RuleOverrides {
        custom,
        ..RuleOverrides::default()
    };
    build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: Some(dir.to_path_buf()),
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: overrides,
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap()
}

#[test]
fn custom_and_subscription_geo_rules_expand_to_bundled_rule_sets() {
    let dir = temp_rule_set_dir(
        "custom-geo",
        &["geoip-us.srs", "geosite-google.srs", "geosite-netflix.srs"],
    );
    let cfg = build_with_rules(
        &dir,
        vec![
            json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
            json!({ "geosite": ["google"], "outbound": "direct" }),
        ],
        // Custom rules persisted before add-time validation existed.
        vec![
            json!({ "geoip": ["us"], "outbound": "direct" }),
            json!({ "geosite": "netflix", "outbound": "direct" }),
        ],
    );

    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        6,
        "2 clash_mode rules + 2 custom + 2 subscription"
    );
    let all = serde_json::to_string(rules).unwrap();
    assert!(
        !all.contains("\"geosite\"") && !all.contains("\"geoip\""),
        "legacy matchers must be removed: {all}"
    );
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    for tag in ["geoip-us", "geosite-google", "geosite-netflix"] {
        let set = sets
            .iter()
            .find(|e| e["tag"] == tag)
            .unwrap_or_else(|| panic!("{tag} must materialize: {sets:?}"));
        assert_eq!(set["type"], "local");
        assert_eq!(
            set["path"],
            serde_json::Value::String(dir.join(format!("{tag}.srs")).to_string_lossy().into())
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn geosite_rules_dropped_when_the_category_is_not_bundled() {
    let dir = temp_rule_set_dir("geosite-missing", &["geosite-us.srs"]);
    let cfg = build_with_rules(
        &dir,
        vec![
            json!({ "geosite": ["us", "not-bundled"], "outbound": "direct" }),
            // A traversal attempt only ever names a file that is not listed.
            json!({ "geosite": ["../../etc/passwd"], "outbound": "direct" }),
        ],
        vec![],
    );
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2, "only the clash_mode rules survive");
    assert!(cfg["route"].get("rule_set").is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_rule_combining_geoip_and_geosite_is_dropped() {
    let dir = temp_rule_set_dir("geo-both", &["geoip-us.srs", "geosite-us.srs"]);
    let cfg = build_with_rules(
        &dir,
        vec![json!({ "geoip": ["us"], "geosite": ["us"], "outbound": "direct" })],
        vec![],
    );
    assert_eq!(cfg["route"]["rules"].as_array().unwrap().len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn geosite_categories_with_a_bang_expand() {
    let dir = temp_rule_set_dir("geo-bang", &["geosite-geolocation-!us.srs"]);
    let cfg = build_with_rules(
        &dir,
        vec![json!({ "geosite": ["geolocation-!us"], "outbound": "a" })],
        vec![],
    );
    assert_eq!(
        cfg["route"]["rule_set"][0]["tag"],
        "geosite-geolocation-!us"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rules_that_never_take_effect() {
    use crate::rule_never_takes_effect as never;
    assert!(never(&json!({ "action": "sniff" })));
    assert!(never(&json!({ "action": "hijack-dns", "protocol": "dns" })));
    // Shadowed by the builder's own Global / Direct rules, or never set.
    assert!(never(&json!({ "clash_mode": "Global", "outbound": "a" })));
    assert!(never(
        &json!({ "clash_mode": "direct", "outbound": "direct" })
    ));
    assert!(never(&json!({ "clash_mode": "Off", "outbound": "a" })));
    // Matches in Rule mode.
    assert!(!never(&json!({ "clash_mode": "Rule", "outbound": "a" })));
    assert!(!never(
        &json!({ "clash_mode": "rule", "domain": ["x.example"], "outbound": "a" })
    ));
    assert!(!never(
        &json!({ "action": "reject", "rule_set": ["geosite-category-ads-all"] })
    ));
    assert!(!never(
        &json!({ "ip_is_private": true, "outbound": "direct" })
    ));
}

fn build_with_dns(dir: &std::path::Path, rules: Vec<Value>, dns: Value) -> Value {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = rules;
    profile.dns = Some(dns);
    build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: Some(dir.to_path_buf()),
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap()
}

fn split_dns(rules: Vec<Value>) -> Value {
    json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "udp", "tag": "edge-dns", "server": "9.9.9.9", "server_port": 53 },
        ],
        "rules": rules,
        "final": "local",
    })
}

#[test]
fn dns_geosite_rule_defines_its_bundled_set_without_a_route_rule() {
    let dir = temp_rule_set_dir("dns-geosite", &["geosite-us.srs"]);
    // The profile's own route rules do not mention geosite-us.
    let cfg = build_with_dns(
        &dir,
        vec![json!({ "domain": ["keep.example"], "outbound": "a" })],
        split_dns(vec![json!({ "geosite": ["us"], "server": "edge-dns" })]),
    );
    let dns_rule = cfg["dns"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["server"] == "edge-dns")
        .expect("dns geosite rule kept");
    assert_eq!(dns_rule["rule_set"], json!(["geosite-us"]));
    assert!(dns_rule.get("geosite").is_none());
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["tag"], "geosite-us");
    assert_eq!(sets[0]["type"], "local");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_geosite_rule_shares_the_set_a_route_rule_declared() {
    let dir = temp_rule_set_dir("dns-geosite-shared", &["geosite-us.srs"]);
    let cfg = build_with_dns(
        &dir,
        vec![json!({ "geosite": ["us"], "outbound": "direct" })],
        split_dns(vec![json!({ "geosite": ["us"], "server": "edge-dns" })]),
    );
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    assert_eq!(sets.len(), 1, "one definition for route and DNS");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_geosite_rule_dropped_when_unusable() {
    let dir = temp_rule_set_dir("dns-geosite-missing", &["geosite-us.srs"]);
    let cfg = build_with_dns(
        &dir,
        vec![],
        split_dns(vec![
            json!({ "geosite": ["not-bundled"], "server": "edge-dns" }),
            // Merging into an existing list would turn AND into OR.
            json!({ "geosite": ["us"], "rule_set": ["other"], "server": "edge-dns" }),
            json!({ "domain": ["keep.example"], "server": "edge-dns" }),
        ]),
    );
    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert!(rules
        .iter()
        .all(|rule| rule.get("geosite").is_none() && rule.get("rule_set").is_none()));
    assert!(rules.iter().any(|rule| rule["domain"][0] == "keep.example"));
    assert!(cfg["route"].get("rule_set").is_none());
    let _ = fs::remove_dir_all(&dir);
}

/// The core rejects the legacy `geoip` DNS field, and a `rule_set` would
/// change what it matches, so such a rule is dropped and the rest stay.
#[test]
fn dns_geoip_rule_is_dropped() {
    let dir = temp_rule_set_dir("dns-geoip", &["geosite-us.srs", "geoip-us.srs"]);
    let cfg = build_with_dns(
        &dir,
        vec![],
        split_dns(vec![
            json!({ "geoip": ["us"], "server": "edge-dns" }),
            json!({ "geosite": ["us"], "server": "edge-dns" }),
        ]),
    );
    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().all(|rule| rule.get("geoip").is_none()),
        "{rules:?}"
    );
    assert!(rules
        .iter()
        .any(|rule| rule["rule_set"] == json!(["geosite-us"])));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dns_block_present() {
    let cfg = build_runtime_json(&build_input_from_nodes(
        LocalTemplate::default(),
        vec![socks("a")],
        None,
    ))
    .unwrap();
    assert_eq!(cfg["dns"]["final"], "local");
    assert_eq!(cfg["dns"]["servers"][0]["type"], "local");

    // Windows system proxy has no TUN peer: it keeps the OS resolver. Pinning
    // public DoT resolvers here strands node server names on port 853 on any
    // network that filters DoT.
    let mut windows_input =
        build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    windows_input.platform = HostPlatform::Windows;
    let win = build_runtime_json(&windows_input).unwrap();
    assert_eq!(win["dns"]["final"], "local");
    assert_eq!(win["dns"]["servers"][0]["type"], "local");
    assert_eq!(win["dns"]["strategy"], "prefer_ipv4");
    assert_eq!(win["route"]["default_domain_resolver"], "local");
}

#[test]
fn windows_tun_uses_the_dot_block_and_system_proxy_does_not() {
    let build = |intent: CaptureIntent| {
        let template = if intent == CaptureIntent::Tun {
            tun_template()
        } else {
            LocalTemplate::default()
        };
        let mut input = build_input_from_nodes(template, vec![socks("a")], None);
        input.platform = HostPlatform::Windows;
        input.capture_intent = intent;
        build_runtime_json(&input).expect("windows build")
    };

    let tun = build(CaptureIntent::Tun);
    assert_eq!(tun["dns"]["final"], "dns-remote-0");
    assert!(
        tun["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["type"] == "tls" && s["server_port"] == 853),
        "a Windows TUN build dials DoT only: {tun:#?}"
    );
    assert_eq!(tun["route"]["default_domain_resolver"], "dns-remote-0");

    let proxy = build(CaptureIntent::Diagnostic);
    assert_eq!(proxy["dns"]["final"], "local");
    assert_eq!(proxy["dns"]["servers"][0]["type"], "local");
    assert_eq!(proxy["route"]["default_domain_resolver"], "local");
}

#[test]
fn windows_system_proxy_recovers_a_cached_dot_only_dns_block() {
    // A profile parsed by an older build kept the TUN shape: no `local`, every
    // upstream on 853, and rules the parser pointed at the DoT anchor.
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "tls", "tag": "dns-remote-0", "server": "1.1.1.1", "server_port": 853,
              "tls": { "enabled": true, "server_name": "cloudflare-dns.com" } },
            { "type": "https", "tag": "dns-remote-1", "server": "dns.google", "server_port": 443,
              "domain_resolver": "dns-remote-0" },
        ],
        "rules": [
            { "domain_suffix": ["lan"], "server": "dns-remote-0" },
        ],
        "final": "dns-remote-0",
    }));

    let mut input = BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::Windows,
    };
    let cfg = build_runtime_json(&input).unwrap();
    assert_eq!(cfg["dns"]["final"], "local");
    let servers = cfg["dns"]["servers"].as_array().unwrap();
    assert_eq!(servers[0]["type"], "local", "the OS resolver is restored");
    assert_eq!(
        servers.iter().find(|s| s["tag"] == "dns-remote-1").unwrap()["domain_resolver"],
        "local",
        "a domain-hosted server bootstraps through the OS resolver again"
    );
    assert_eq!(
        cfg["dns"]["rules"][0]["server"], "local",
        "the auto-generated suffix rule follows `final`"
    );
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");

    // The same profile under a TUN capture keeps the DoT shape untouched.
    input.capture_intent = CaptureIntent::Tun;
    input.template = tun_template();
    let tun = build_runtime_json(&input).unwrap();
    assert_eq!(tun["dns"]["final"], "dns-remote-0");
    assert!(
        tun["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["type"] != "local"),
        "a Windows TUN build must not emit `local`"
    );
}

fn windows_input_with_dns(dns: Value, intent: CaptureIntent) -> BuildInput {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(dns);
    let template = if intent == CaptureIntent::Tun {
        tun_template()
    } else {
        LocalTemplate::default()
    };
    let mut input = build_input_from_nodes(template, vec![socks("a")], None);
    input.profile = Arc::new(profile);
    input.platform = HostPlatform::Windows;
    input.capture_intent = intent;
    input
}

/// A block without `final` must not have `domain_resolver` written into every
/// server: `fakeip` and `rcode` reject the field and sing-box refuses to load.
#[test]
fn windows_system_proxy_leaves_servers_untouched_without_a_final() {
    let cfg = build_runtime_json(&windows_input_with_dns(
        json!({
            "servers": [
                { "type": "udp", "tag": "u", "server": "1.1.1.1", "server_port": 53 },
                { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            ],
            "rules": [ { "query_type": ["A", "AAAA"], "server": "fakeip" } ],
        }),
        CaptureIntent::Diagnostic,
    ))
    .unwrap();
    for server in cfg["dns"]["servers"].as_array().unwrap() {
        assert!(
            server.get("domain_resolver").is_none(),
            "no bootstrap resolver is invented: {server}"
        );
    }
    assert_eq!(cfg["dns"]["servers"][0]["type"], "udp");
}

/// A provider DoH resolver on 443 never dials 853, so the repair must not
/// demote it to the OS resolver.
#[test]
fn windows_system_proxy_keeps_a_provider_resolver_that_is_not_dot() {
    let doh = json!({
        "servers": [
            { "type": "https", "tag": "doh", "server": "1.1.1.1", "server_port": 443,
              "path": "/dns-query",
              "tls": { "enabled": true, "server_name": "cloudflare-dns.com" } },
        ],
        "rules": [ { "domain_suffix": ["ads.example"], "server": "doh" } ],
        "final": "doh",
    });
    let cfg = build_runtime_json(&windows_input_with_dns(
        doh.clone(),
        CaptureIntent::Diagnostic,
    ))
    .unwrap();
    assert_eq!(cfg["dns"]["final"], "doh", "the provider resolver stays");
    assert_eq!(cfg["dns"]["rules"][0]["server"], "doh");
    assert_eq!(
        cfg["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["type"] == "local")
            .count(),
        0,
        "no OS resolver is forced into a provider block"
    );
    assert_eq!(cfg["route"]["default_domain_resolver"], "doh");
}

#[test]
fn windows_system_proxy_rewrites_logical_rules_naming_the_anchor() {
    let cfg = build_runtime_json(&windows_input_with_dns(
        json!({
            "servers": [
                { "type": "tls", "tag": "dns-remote-0", "server": "1.1.1.1", "server_port": 853,
                  "tls": { "enabled": true, "server_name": "cloudflare-dns.com" } },
            ],
            "rules": [
                { "type": "logical", "mode": "and", "rules": [
                    { "domain_suffix": ["lan"], "server": "dns-remote-0" },
                ] },
            ],
            "final": "dns-remote-0",
        }),
        CaptureIntent::Diagnostic,
    ))
    .unwrap();
    assert_eq!(cfg["dns"]["final"], "local");
    assert_eq!(
        cfg["dns"]["rules"][0]["rules"][0]["server"], "local",
        "nested logical rules follow `final` too"
    );
}

/// The built-in IP anchor exists for the TUN path. A system-proxy build drops it
/// rather than rewriting it to the probed DoT pair.
#[test]
fn windows_system_proxy_drops_the_builtin_dot_anchor() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "https", "tag": "dns-remote-0", "server": "dns.google", "server_port": 443,
              "domain_resolver": "dns-remote-anchor" },
            { "type": "tls", "tag": "dns-remote-anchor", "server": "1.1.1.1", "server_port": 853,
              "__ice_builtin_dot_anchor": true },
        ],
        "final": "dns-remote-anchor",
        "strategy": "ipv4_only",
    }));
    let mut input = build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    input.profile = Arc::new(profile);
    input.platform = HostPlatform::Windows;
    let cfg = build_runtime_json(&input).unwrap();

    let servers = cfg["dns"]["servers"].as_array().unwrap();
    assert!(
        servers.iter().all(|s| s["server_port"] != 853),
        "no DoT endpoint survives outside TUN: {servers:?}"
    );
    assert!(servers
        .iter()
        .all(|s| s.get("__ice_builtin_dot_anchor").is_none()));
    assert_eq!(cfg["dns"]["final"], "local");
    assert_eq!(
        servers.iter().find(|s| s["tag"] == "dns-remote-0").unwrap()["domain_resolver"],
        "local"
    );
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");
}

#[test]
fn ipv6_switches_choose_the_dns_strategy() {
    let build = |platform: HostPlatform, intent: CaptureIntent, ipv6: bool, prefer: bool| {
        let mut template = if intent == CaptureIntent::Tun {
            tun_template()
        } else {
            LocalTemplate::default()
        };
        template.ipv6 = ipv6;
        template.prefer_ipv6 = prefer;
        let mut input = build_input_from_nodes(template, vec![socks("a")], None);
        input.platform = platform;
        input.capture_intent = intent;
        build_runtime_json(&input).expect("build")
    };

    assert_eq!(
        build(HostPlatform::MacOs, CaptureIntent::Diagnostic, false, false)["dns"]["strategy"],
        "ipv4_only"
    );
    assert_eq!(
        build(HostPlatform::MacOs, CaptureIntent::Diagnostic, true, false)["dns"]["strategy"],
        "prefer_ipv4"
    );
    assert_eq!(
        build(HostPlatform::MacOs, CaptureIntent::Diagnostic, true, true)["dns"]["strategy"],
        "prefer_ipv6"
    );
    // System proxy on Windows follows the switches; TUN stays IPv4-only.
    assert_eq!(
        build(HostPlatform::Windows, CaptureIntent::Diagnostic, true, true)["dns"]["strategy"],
        "prefer_ipv6"
    );
    assert_eq!(
        build(HostPlatform::Windows, CaptureIntent::Tun, true, true)["dns"]["strategy"],
        "ipv4_only"
    );
    // Mobile TUN is not the Windows TUN path and keeps the preference.
    assert_eq!(
        build(HostPlatform::Android, CaptureIntent::Tun, true, true)["dns"]["strategy"],
        "prefer_ipv6"
    );
}

#[test]
fn ipv6_switches_override_the_profile_dns_strategy() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [{ "type": "local", "tag": "local" }],
        "final": "local",
        "strategy": "ipv6_only",
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "local", "strategy": "ipv6_only" },
        ],
    }));
    profile.route.rules = vec![json!({
        "action": "resolve",
        "strategy": "ipv6_only",
    })];
    let build = |template: LocalTemplate| {
        let input = BuildInput {
            template,
            profile: Arc::new(profile.clone()),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Diagnostic,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        };
        build_runtime_json(&input).expect("build")
    };

    let disabled = build(LocalTemplate {
        ipv6: false,
        ..LocalTemplate::default()
    });
    assert_eq!(disabled["dns"]["strategy"], "ipv4_only");
    assert!(
        disabled["dns"]["rules"][0].get("strategy").is_none(),
        "legacy rule-level strategy must be dropped for sing-box 1.14"
    );
    let resolve_rule = disabled["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["action"] == "resolve")
        .expect("profile resolve rule");
    assert_eq!(resolve_rule["strategy"], "ipv4_only");

    let preferred = build(LocalTemplate {
        ipv6: true,
        prefer_ipv6: true,
        ..LocalTemplate::default()
    });
    assert_eq!(preferred["dns"]["strategy"], "prefer_ipv6");
    assert!(preferred["dns"]["rules"][0].get("strategy").is_none());
    let resolve_rule = preferred["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| rule["action"] == "resolve")
        .expect("profile resolve rule");
    assert_eq!(resolve_rule["strategy"], "prefer_ipv6");
}

#[test]
fn direct_only_config_uses_the_ipv6_switches() {
    let template = LocalTemplate {
        ipv6: true,
        prefer_ipv6: true,
        ..LocalTemplate::default()
    };
    let cfg = build_direct_only_config(&template, CaptureIntent::Diagnostic, HostPlatform::MacOs)
        .expect("direct-only");
    assert_eq!(cfg["dns"]["strategy"], "prefer_ipv6");
}

#[test]
fn fakeip_aaaa_falls_through_when_ipv6_is_enabled() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "query_type": ["AAAA"], "server": "fakeip" },
        ],
        "final": "local",
    }));
    let make = |ipv6: bool| {
        let input = BuildInput {
            template: LocalTemplate {
                ipv6,
                ..LocalTemplate::default()
            },
            profile: Arc::new(profile.clone()),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Diagnostic,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        };
        build_runtime_json(&input).expect("build")
    };

    let with_ipv6 = make(true);
    let rules = with_ipv6["dns"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1, "AAAA-only fake-ip rule must be dropped");
    assert_eq!(rules[0]["query_type"], json!(["A"]));
    assert_eq!(with_ipv6["dns"]["strategy"], "prefer_ipv4");

    let without_ipv6 = make(false);
    let rules = without_ipv6["dns"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2, "IPv4-only builds keep the fake-ip rules");
    assert_eq!(rules[0]["query_type"], json!(["A", "AAAA"]));
    assert_eq!(without_ipv6["dns"]["strategy"], "ipv4_only");
}

#[test]
fn fakeip_aaaa_handles_string_and_broad_rules() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": "AAAA", "server": "fakeip" },
            { "query_type": "A", "server": "fakeip" },
            { "domain_suffix": ["broad.example"], "server": "fakeip" },
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
        ],
        "final": "local",
    }));
    let input = BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    };
    let cfg = build_runtime_json(&input).expect("build");
    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 3, "an AAAA-only string rule must be dropped");
    assert_eq!(
        rules[0]["query_type"],
        json!("A"),
        "a non-AAAA string rule stays untouched"
    );
    assert_eq!(
        rules[1]["query_type"],
        json!(["A"]),
        "a broad fake-ip rule is narrowed to A"
    );
    assert_eq!(rules[2]["query_type"], json!(["A"]));
}

#[test]
fn fakeip_with_inet6_range_keeps_aaaa_when_ipv6_is_enabled() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip4", "inet4_range": "198.18.0.0/15" },
            {
                "type": "fakeip",
                "tag": "fakeip6",
                "inet4_range": "198.19.0.0/16",
                "inet6_range": "2001:db8::/32",
            },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip4" },
            { "query_type": ["A", "AAAA"], "server": "fakeip6" },
        ],
        "final": "local",
    }));
    let input = BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    };
    let cfg = build_runtime_json(&input).expect("build");
    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2, "both fake-ip rules stay");
    assert_eq!(
        rules[0]["query_type"],
        json!(["A"]),
        "the IPv4-only fake-ip server drops AAAA"
    );
    assert_eq!(
        rules[1]["query_type"],
        json!(["A", "AAAA"]),
        "an IPv6-capable fake-ip server keeps AAAA"
    );
}

#[test]
fn legacy_dns_rules_keep_the_block_in_legacy_mode() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "ip_is_private": true, "server": "local" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            ipv6: true,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .expect("legacy DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        1,
        "the query_type-only fake-ip rule must be dropped instead of matching every query"
    );
    assert_eq!(rules[0]["ip_is_private"], true);
    assert!(
        rules
            .iter()
            .all(|rule| rule.get("server") != Some(&json!("fakeip"))),
        "a leftover action-only fake-ip rule would route every query to fake-ip"
    );
}

#[test]
fn legacy_dns_query_type_rules_do_not_become_unconditional() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "local", "tag": "remote" },
        ],
        "rules": [
            { "ip_is_private": true, "server": "local" },
            { "query_type": ["AAAA"], "server": "local" },
            { "query_type": ["A"], "server": "remote" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect("legacy DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["ip_is_private"], true);
    assert!(
        rules
            .iter()
            .all(|rule| rule.get("server") != Some(&json!("remote"))),
        "the A-only rule must not turn into a catch-all remote route"
    );
}

#[test]
fn dns_rules_reject_mixed_legacy_and_response_matching() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [{ "type": "local", "tag": "local" }],
        "rules": [
            { "match_response": true, "ip_cidr": ["10.0.0.0/8"], "server": "local" },
            { "ip_is_private": true, "server": "local" },
        ],
        "final": "local",
    }));
    let err = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect_err("mixed DNS modes must fail with a clear error");

    assert!(
        err.to_string().contains("legacy address filters"),
        "unexpected error: {err}"
    );
}

#[test]
fn rule_set_legacy_dns_mode_strips_profile_address_family_fields() {
    // A DNS rule that references a generated GeoIP rule-set can force legacy
    // mode even when the profile has no inline legacy address filter. Any
    // `query_type` left in the block would then make sing-box 1.14 reject it.
    let dir = std::env::temp_dir().join(format!(
        "ice-box-dns-ruleset-legacy-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("geoip-us.srs"), b"srs").unwrap();

    let mut profile = profile_with_geoip(&["us"]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "local", "tag": "remote" },
        ],
        "rules": [
            { "rule_set": ["geoip-us"], "server": "local" },
            { "query_type": ["AAAA"], "server": "local" },
            { "query_type": ["A"], "server": "remote" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            ipv6: true,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: Some(dir.clone()),
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect("rule-set legacy DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        1,
        "address-family-only rules must not survive as unconditional routes"
    );
    assert_eq!(rules[0]["rule_set"][0], "geoip-us");
    assert!(rules.iter().all(|rule| rule.get("query_type").is_none()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn domain_only_dns_rule_set_keeps_fakeip_query_type_rules() {
    // GeoSite sets contain domains, not ip_cidr. Referencing one must not
    // force legacy DNS mode or drop the fake-ip query_type rule.
    let dir = std::env::temp_dir().join(format!(
        "ice-box-dns-ruleset-domain-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("geosite-us.srs"), b"srs").unwrap();

    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "geosite-us",
        "format": "binary",
        "path": dir.join("geosite-us.srs").to_string_lossy(),
    })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "rule_set": ["geosite-us"], "server": "local" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            ipv6: true,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .expect("domain-only rule-set DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    let fakeip_rule = rules
        .iter()
        .find(|rule| rule.get("server").and_then(Value::as_str) == Some("fakeip"))
        .expect("fake-ip query_type rule must survive a domain-only rule-set");
    assert!(
        fakeip_rule.get("query_type").is_some(),
        "modern DNS mode must keep query_type"
    );
    assert!(rules
        .iter()
        .any(|rule| rule.get("rule_set") == Some(&json!(["geosite-us"]))));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn source_format_ip_rule_set_forces_legacy_dns_mode() {
    // An imported local rule-set can use any tag. Its source (JSON) contents
    // decide whether it is a pure-IP filter, not the `geoip-*` name.
    let dir = temp_ruleset_dir("ice-box-dns-source-ip");
    fs::write(
        dir.join("custom-ip.json"),
        br#"{"version":3,"rules":[{"type":"logical","mode":"and","rules":[{"ip_cidr":["10.0.0.0/8"]}]}]}"#,
    )
    .unwrap();

    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "custom-ip",
        "format": "source",
        "path": dir.join("custom-ip.json").to_string_lossy(),
    })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "rule_set": ["custom-ip"], "server": "local" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            ipv6: true,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .expect("source-format IP rule-set DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        1,
        "address-family-only rules must not survive as unconditional routes"
    );
    assert_eq!(rules[0]["rule_set"][0], "custom-ip");
    assert!(rules.iter().all(|rule| rule.get("query_type").is_none()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn source_format_domain_rule_set_keeps_fakeip_query_type_rules() {
    let dir = temp_ruleset_dir("ice-box-dns-source-domain");
    fs::write(
        dir.join("custom-domains.json"),
        br#"{"version":3,"rules":[{"domain_suffix":["example.com"]}]}"#,
    )
    .unwrap();

    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "custom-domains",
        "format": "source",
        "path": dir.join("custom-domains.json").to_string_lossy(),
    })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "rule_set": ["custom-domains"], "server": "local" },
        ],
        "final": "local",
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            ipv6: true,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .expect("source-format domain rule-set DNS build");

    let rules = cfg["dns"]["rules"].as_array().unwrap();
    let fakeip_rule = rules
        .iter()
        .find(|rule| rule.get("server").and_then(Value::as_str) == Some("fakeip"))
        .expect("domain-only source set must keep the fake-ip query_type rule");
    assert!(
        fakeip_rule.get("query_type").is_some(),
        "modern DNS mode must keep query_type"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn source_format_domain_rule_set_with_geoip_name_keeps_fakeip_query_type_rules() {
    // A source-format set registered under a `geoip-*` tag or file name can
    // still contain only domains. The on-disk contents must win over the
    // binary-set name heuristic, or the whole DNS block silently drops
    // fake-IP.
    for (label, tag, file_name) in [
        ("tag", "geoip-custom", "custom-domains.json"),
        ("file", "custom-domains", "geoip-custom.json"),
    ] {
        let dir = temp_ruleset_dir(&format!("ice-box-dns-source-geoip-domain-{label}"));
        fs::write(
            dir.join(file_name),
            br#"{"version":3,"rules":[{"domain_suffix":["example.com"]}]}"#,
        )
        .unwrap();

        let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
        profile.route.rule_sets = vec![json!({
            "type": "local",
            "tag": tag,
            "format": "source",
            "path": dir.join(file_name).to_string_lossy(),
        })];
        profile.dns = Some(json!({
            "servers": [
                { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
                { "type": "local", "tag": "local" },
            ],
            "rules": [
                { "query_type": ["A", "AAAA"], "server": "fakeip" },
                { "rule_set": [tag], "server": "local" },
            ],
            "final": "local",
        }));
        let cfg = build_runtime_json(&BuildInput {
            template: LocalTemplate {
                ipv6: true,
                ..LocalTemplate::default()
            },
            profile: Arc::new(profile),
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
        .expect("geoip-named domain-only source rule-set DNS build");

        let rules = cfg["dns"]["rules"].as_array().unwrap();
        let fakeip_rule = rules
            .iter()
            .find(|rule| rule.get("server").and_then(Value::as_str) == Some("fakeip"))
            .unwrap_or_else(|| {
                panic!("{label}: domain-only source set must keep the fake-ip query_type rule")
            });
        assert!(
            fakeip_rule.get("query_type").is_some(),
            "{label}: modern DNS mode must keep query_type"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn legacy_rule_set_reference_with_modern_features_is_rejected() {
    // A source-format pure-IP set forces legacy mode even without an inline
    // address filter. Combining it with `evaluate` makes sing-box reject the
    // config, so the build must report the clear error instead.
    let dir = temp_ruleset_dir("ice-box-dns-source-mixed");
    fs::write(
        dir.join("custom-ip.json"),
        br#"{"version":3,"rules":[{"ip_cidr":["10.0.0.0/8"]}]}"#,
    )
    .unwrap();

    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "custom-ip",
        "format": "source",
        "path": dir.join("custom-ip.json").to_string_lossy(),
    })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "local", "tag": "remote" },
        ],
        "rules": [
            { "action": "evaluate", "server": "remote" },
            { "rule_set": ["custom-ip"], "server": "local" },
        ],
        "final": "local",
    }));
    let err = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect_err("legacy rule-set plus evaluate must fail with a clear error");

    assert!(
        err.to_string().contains("legacy address filters"),
        "unexpected error: {err}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_geoip_rule_set_reference_with_modern_features_is_rejected() {
    // The tag-based GeoIP heuristic must feed the same mixed-mode guard as an
    // inspected source set.
    let dir = temp_ruleset_dir("ice-box-dns-geoip-mixed");
    fs::write(dir.join("geoip-us.srs"), b"srs").unwrap();

    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "geoip-us",
        "format": "binary",
        "path": dir.join("geoip-us.srs").to_string_lossy(),
    })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "local", "tag": "remote" },
        ],
        "rules": [
            { "action": "evaluate", "server": "remote" },
            { "rule_set": ["geoip-us"], "server": "local" },
        ],
        "final": "local",
    }));
    let err = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect_err("legacy GeoIP rule-set plus evaluate must fail with a clear error");

    assert!(
        err.to_string().contains("legacy address filters"),
        "unexpected error: {err}"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn temp_ruleset_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn dns_rules_reject_legacy_with_response_actions() {
    for disabling_rule in [
        json!({ "action": "respond", "server": "local" }),
        json!({ "race": true, "server": "local" }),
        json!({ "speculative": true, "server": "local" }),
        json!({ "disable_optimistic_cache": true, "server": "local" }),
    ] {
        let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
        profile.dns = Some(json!({
            "servers": [{ "type": "local", "tag": "local" }],
            "rules": [
                { "ip_is_private": true, "server": "local" },
                disabling_rule,
            ],
            "final": "local",
        }));
        let err = build_runtime_json(&BuildInput {
            template: LocalTemplate::default(),
            profile: Arc::new(profile),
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
        .expect_err("other legacy-mode-disabling features must fail with a clear error");

        assert!(
            err.to_string().contains("legacy address filters"),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn fakeip_inet6_range_inside_fc00_7_strips_aaaa() {
    // Both TUN shapes exclude fc00::/7 from capture, so a fake-ip range there
    // answers AAAA with addresses the tunnel never sees; treat it as IPv4-only.
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            {
                "type": "fakeip",
                "tag": "fakeip-ula",
                "inet4_range": "198.18.0.0/15",
                "inet6_range": "fc00::/18",
            },
            {
                "type": "fakeip",
                "tag": "fakeip-global",
                "inet4_range": "198.19.0.0/16",
                "inet6_range": "2001:db8::/32",
            },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip-ula" },
            { "query_type": ["A", "AAAA"], "server": "fakeip-global" },
        ],
        "final": "local",
    }));
    let input = BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    };
    let cfg = build_runtime_json(&input).expect("build");
    let rules = cfg["dns"]["rules"].as_array().unwrap();
    assert_eq!(
        rules[0]["query_type"],
        json!(["A"]),
        "an inet6_range inside the TUN exclusion must drop AAAA"
    );
    assert_eq!(
        rules[1]["query_type"],
        json!(["A", "AAAA"]),
        "a routable inet6_range keeps AAAA"
    );
}

#[test]
fn windows_resolver_keeps_a_direct_final_tag() {
    // The minimal block: the `final` server is an IP-hosted DoT anchor.
    let dns = json!({
        "servers": [
            { "type": "tls", "tag": "dns-remote-0", "server": "9.9.9.9", "server_port": 853 },
            { "type": "tls", "tag": "dns-remote-1", "server": "1.0.0.1", "server_port": 853 },
        ],
        "final": "dns-remote-0",
    });
    assert_eq!(
        select_default_domain_resolver(&dns).as_deref(),
        Some("dns-remote-0")
    );

    // An explicit `detour: direct` dials directly too.
    let explicit_direct = json!({
        "servers": [
            { "type": "tls", "tag": "edge-dns", "server": "9.9.9.9", "detour": "direct" },
            { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "detour": "proxy" },
        ],
        "final": "edge-dns",
    });
    assert_eq!(
        select_default_domain_resolver(&explicit_direct).as_deref(),
        Some("edge-dns")
    );

    // A `final` tag matching no server keeps the tag; the builder replaces
    // such blocks via `dns_block_is_usable` before this runs.
    let dangling_final = json!({
        "servers": [{ "type": "tls", "tag": "edge-dns", "server": "9.9.9.9" }],
        "final": "missing",
    });
    assert_eq!(
        select_default_domain_resolver(&dangling_final).as_deref(),
        Some("missing")
    );
}

#[test]
fn windows_resolver_skips_a_detoured_final_tag() {
    // The injected uri_list block: `final` is the proxy-detoured `remote-dns`,
    // so the route default must move to the directly-dialable `edge-dns`.
    let dns = json!({
        "servers": [
            { "type": "tls", "tag": "edge-dns", "server": "9.9.9.9", "server_port": 853 },
            {
                "type": "https",
                "tag": "remote-dns",
                "server": "1.1.1.1",
                "server_port": 443,
                "path": "/dns-query",
                "detour": "proxy",
            },
        ],
        "final": "remote-dns",
    });
    assert_eq!(
        select_default_domain_resolver(&dns).as_deref(),
        Some("edge-dns")
    );

    // Untagged servers are never picked, even when they dial directly.
    let untagged_first = json!({
        "servers": [
            { "type": "tls", "server": "9.9.9.9", "server_port": 853 },
            { "type": "tls", "tag": "edge-dns", "server": "9.9.9.9", "server_port": 853 },
            { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "detour": "proxy" },
        ],
        "final": "remote-dns",
    });
    assert_eq!(
        select_default_domain_resolver(&untagged_first).as_deref(),
        Some("edge-dns")
    );
}

#[test]
fn windows_resolver_skips_direct_servers_that_cannot_resolve_upstreams() {
    // `local` / `fakeip` / `rcode` dial directly but answer from the OS, a
    // synthetic pool, or a fixed error: none of them can resolve a node's
    // server domain, so the fallback walks past them to a real upstream.
    let dns = json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "rcode", "tag": "rcode" },
            { "type": "tls", "tag": "edge-dns", "server": "9.9.9.9", "server_port": 853 },
            { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "detour": "proxy" },
        ],
        "final": "remote-dns",
    });
    assert_eq!(
        select_default_domain_resolver(&dns).as_deref(),
        Some("edge-dns")
    );
}

#[test]
fn windows_resolver_stays_unset_without_a_direct_upstream_resolver() {
    // The only direct servers cannot resolve upstream names and every real
    // resolver is detoured: the key stays unset instead of pointing at one of
    // them.
    let dns = json!({
        "servers": [
            { "type": "rcode", "tag": "rcode" },
            { "type": "local", "tag": "local" },
            { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "detour": "proxy" },
        ],
        "final": "remote-dns",
    });
    assert_eq!(select_default_domain_resolver(&dns), None);
}

#[test]
fn windows_resolver_stays_unset_when_every_server_is_detoured() {
    // A detoured resolver is the DNS loop itself (the proxy dial needs the
    // node's server domain resolved first), so there is no fallback: the
    // route key stays unset and sing-box keeps its own resolution instead.
    let dns = json!({
        "servers": [
            { "type": "tls", "tag": "edge-dns", "server": "9.9.9.9", "detour": "proxy" },
            { "type": "https", "tag": "remote-dns", "server": "1.1.1.1", "detour": "proxy" },
        ],
        "final": "remote-dns",
    });
    assert_eq!(select_default_domain_resolver(&dns), None);
}

#[test]
fn select_resolver_falls_back_without_a_final_tag_and_skips_fakeip() {
    let dns = json!({
        "servers": [{ "type": "tls", "tag": "edge-dns", "server": "9.9.9.9" }],
    });
    assert_eq!(
        select_default_domain_resolver(&dns).as_deref(),
        Some("edge-dns")
    );

    let fakeip_only = json!({
        "servers": [{ "type": "fakeip", "tag": "fakeip" }],
        "final": "fakeip",
    });
    assert_eq!(select_default_domain_resolver(&fakeip_only), None);
}

#[test]
fn disabled_subscription_rules_dropped_and_custom_rules_prepended() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = vec![
        json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
        json!({ "domain_suffix": ["drop.com"], "outbound": "direct" }),
    ];
    let drop_fp = rule_fingerprint(&profile.route.rules[1]);
    let mut overrides = RuleOverrides::default();
    overrides.set_disabled(drop_fp, true);
    overrides.custom.push(json!({
        "domain_suffix": ["custom.com"],
        "outbound": "block",
    }));
    overrides
        .custom
        .push(json!({ "domain": ["off.com"], "outbound": "direct" }));
    let off_fp = rule_fingerprint(&overrides.custom[1]);
    overrides.set_disabled(off_fp, true);

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: overrides,
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();

    let rules = cfg["route"]["rules"].as_array().unwrap();
    let tags: Vec<String> = rules
        .iter()
        .filter(|r| r.get("domain_suffix").is_some() || r.get("domain").is_some())
        .map(|r| {
            r["domain_suffix"][0]
                .as_str()
                .or_else(|| r["domain"][0].as_str())
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        tags,
        ["custom.com", "keep.com"],
        "clash_mode rules first, then active custom rules; disabled rules dropped"
    );
    assert!(!tags.iter().any(|t| t == "drop.com"));
    assert!(
        !tags.iter().any(|t| t == "off.com"),
        "custom rules disabled by an older version are dropped"
    );
}

#[test]
fn custom_rules_with_unknown_outbound_skipped_not_fatal() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = vec![json!({
        "domain_suffix": ["keep.com"],
        "outbound": "direct",
    })];
    let mut overrides = RuleOverrides::default();
    overrides.custom.push(json!({
        "domain_suffix": ["ghost.com"],
        "outbound": "ghost-node",
    }));
    overrides.custom.push(json!({
        "domain_suffix": ["ok.com"],
        "outbound": "a",
    }));

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: overrides,
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();

    let rules = cfg["route"]["rules"].as_array().unwrap();
    let kept: Vec<String> = rules
        .iter()
        .filter(|r| r.get("domain_suffix").is_some())
        .map(|r| r["domain_suffix"][0].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        kept,
        ["ok.com", "keep.com"],
        "custom rule referencing a missing outbound is skipped, not fatal"
    );
}

#[test]
fn custom_rules_with_unknown_rule_set_skipped_keeps_existing() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "tag": "geoip-us",
        "type": "local",
        "path": "geoip/geoip-us.srs"
    })];
    let mut overrides = RuleOverrides::default();
    overrides.custom.push(json!({
        "rule_set": ["geoip-us"],
        "outbound": "direct",
    }));
    overrides.custom.push(json!({
        "rule_set": ["geoip-missing"],
        "outbound": "direct",
    }));

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: overrides,
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();

    let rules = cfg["route"]["rules"].as_array().unwrap();
    let kept: Vec<String> = rules
        .iter()
        .filter_map(|r| {
            r.get("rule_set")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    assert_eq!(
        kept,
        ["geoip-us"],
        "custom rule referencing a missing rule-set is skipped, not fatal"
    );
}

#[test]
fn string_rule_set_refs_are_checked_like_arrays() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({
        "tag": "geoip-us",
        "type": "local",
        "path": "geoip/geoip-us.srs"
    })];
    profile.route.rules = vec![
        json!({ "rule_set": "geoip-us", "outbound": "direct" }),
        json!({ "rule_set": "geoip-missing", "outbound": "direct" }),
    ];
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect("string rule_set must not fail the build");
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().any(|rule| rule["rule_set"] == "geoip-us"),
        "known string rule_set is kept: {rules:?}"
    );
    assert!(
        rules.iter().all(|rule| rule["rule_set"] != "geoip-missing"),
        "unknown string rule_set is dropped: {rules:?}"
    );
}

#[test]
fn remote_rule_sets_and_hosts_dns_are_dropped_for_user_mode() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![
        json!({
            "tag": "evil",
            "type": "remote",
            "url": "https://evil.example/geoip.srs"
        }),
        json!({
            "tag": "ok",
            "type": "local",
            "path": "geoip/ok.srs"
        }),
    ];
    profile.route.rules = vec![
        json!({ "rule_set": ["evil"], "outbound": "direct" }),
        json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
    ];
    profile.dns = Some(json!({
        "servers": [
            { "type": "hosts", "tag": "hosts", "path": "/etc/passwd" }
        ],
        "final": "hosts"
    }));

    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .unwrap();

    let sets = cfg["route"]["rule_set"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        sets.iter().all(|s| s["tag"] != "evil"),
        "remote rule_set must not reach the user-mode core: {sets:?}"
    );
    assert!(
        sets.iter().any(|s| s["tag"] == "ok"),
        "local rule_set is kept: {sets:?}"
    );
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert!(
        rules
            .iter()
            .all(|r| r.get("rule_set") != Some(&json!(["evil"]))),
        "rules that only referenced the remote set must be dropped"
    );
    assert!(
        rules
            .iter()
            .any(|r| r.get("domain_suffix") == Some(&json!(["keep.com"]))),
        "unrelated rules stay"
    );
    assert!(
        cfg["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["type"] != "hosts"),
        "hosts DNS must not reach the core"
    );
    assert_eq!(cfg["dns"]["final"], "local");
}

#[test]
fn subscription_rule_with_unknown_outbound_still_fails() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = vec![json!({
        "domain_suffix": ["bad.com"],
        "outbound": "ghost-node",
    })];
    let err = build_runtime_config(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect_err("subscription rule with unknown outbound must still fail");
    assert!(matches!(err, ConfigError::RouteInvalid(_)));
}

#[test]
fn proxy_mode_rule_keeps_rules_and_subscription_final() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.final_outbound = "direct".into();
    profile.route.rules = vec![
        json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
        json!({ "domain_suffix": ["proxy.com"], "outbound": "a" }),
    ];
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .unwrap();
    assert_eq!(cfg["route"]["final"], "direct");
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 4, "2 clash_mode rules + 2 subscription rules");
    assert_eq!(
        clash_rules(&cfg),
        [("global", "proxy"), ("direct", "direct")]
    );
}

#[test]
fn proxy_mode_global_keeps_rules_with_clash_mode_global_target() {
    let profile = NormalizedProfile {
        nodes: vec![socks("a"), socks("b")],
        groups: vec![NormalizedOutbound {
            tag: "Proxies".into(),
            outbound: std::sync::Arc::new(json!({
                "type": "selector",
                "tag": "Proxies",
                "outbounds": ["a", "b"],
                "default": "a",
            })),
        }],
        route: NormalizedRoute {
            final_outbound: "direct".into(),
            rules: vec![
                json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
                json!({ "domain_suffix": ["proxy.com"], "outbound": "a" }),
            ],
            rule_sets: vec![json!({"type": "local", "tag": "set-a", "path": "geoip/set-a.srs"})],
        },
        dns: None,
        default_outbound: Some("Proxies".into()),
        parse_stats: ProfileParseStats::default(),
    };
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            proxy_mode: ProxyMode::Global,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .unwrap();
    assert_eq!(
        cfg["route"]["final"], "direct",
        "final stays at rule-mode value"
    );
    assert_eq!(
        clash_rules(&cfg),
        [("global", "Proxies"), ("direct", "direct")],
        "global clash rule targets the top group so node selection keeps working"
    );
    assert!(
        cfg["route"]["rule_set"]
            .as_array()
            .is_some_and(|s| s.iter().any(|e| e["tag"] == "set-a")),
        "global mode must keep rule_sets"
    );
}

#[test]
fn proxy_mode_global_without_groups_uses_injected_proxy_selector() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.final_outbound = "direct".into();
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            proxy_mode: ProxyMode::Global,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .unwrap();
    assert_eq!(cfg["route"]["final"], "direct");
    assert_eq!(
        clash_rules(&cfg)[0],
        ("global", "proxy"),
        "flat profiles route global through the injected proxy selector"
    );
    assert!(
        cfg["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["tag"] == "proxy" && o["type"] == "selector"),
        "injected proxy selector must exist"
    );
}

#[test]
fn proxy_mode_direct_keeps_rules_with_clash_mode_direct() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.final_outbound = "a".into();
    profile.route.rules = vec![json!({ "domain_suffix": ["keep.com"], "outbound": "a" })];
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            proxy_mode: ProxyMode::Direct,
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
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
    .unwrap();
    assert_eq!(cfg["route"]["final"], "a", "final stays at rule-mode value");
    assert_eq!(
        clash_rules(&cfg)[1],
        ("direct", "direct"),
        "direct clash rule routes everything direct"
    );
}

#[test]
fn clash_api_block_carries_default_mode_in_all_modes() {
    for mode in [ProxyMode::Rule, ProxyMode::Global, ProxyMode::Direct] {
        let cfg = build_runtime_json(&build_input_from_nodes(
            LocalTemplate {
                proxy_mode: mode,
                ..LocalTemplate::default()
            },
            vec![socks("a")],
            None,
        ))
        .unwrap();
        let api = &cfg["experimental"]["clash_api"];
        assert_eq!(api["default_mode"], clash_mode_name(mode));
        assert_eq!(api["secret"], ice_types::EXAMPLE_CLASH_API_SECRET);
        assert!(
            api.get("mode_list").is_none(),
            "mode_list must not be emitted (rejected by the pinned core)"
        );
        assert!(
            cfg["experimental"].get("cache_file").is_none(),
            "cache_file must stay disabled (Slice 4c lock)"
        );
    }
}

#[test]
fn restore_runtime_config_from_bak_copies_previous() {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-config-bak-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.json");
    let bak = dir.join("config.json.bak");
    fs::write(&config, b"new-bad").unwrap();
    fs::write(&bak, b"old-good").unwrap();

    assert!(restore_runtime_config_from_bak(&config, &bak).unwrap());
    assert_eq!(fs::read_to_string(&config).unwrap(), "old-good");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_runtime_config_from_bak_missing_returns_false() {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-config-no-bak-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.json");
    fs::write(&config, b"keep").unwrap();

    assert!(!restore_runtime_config_from_bak(&config, &dir.join("config.json.bak")).unwrap());
    assert_eq!(fs::read_to_string(&config).unwrap(), "keep");

    let _ = fs::remove_dir_all(&dir);
}

// --- CaptureIntent, TUN config generation, structural intent checks ---

#[test]
fn tun_gate_status_is_stable_per_platform() {
    let macos = tun_gate_for(HostPlatform::MacOs);
    assert!(macos.ready, "macos_tun_ready");
    assert_eq!(macos.reason, None);

    let windows = tun_gate_for(HostPlatform::Windows);
    assert!(windows.ready, "windows_tun_ready");
    assert_eq!(windows.reason, None);

    let linux = tun_gate_for(HostPlatform::Linux);
    assert!(linux.ready, "linux_tun_ready is green");
    assert_eq!(linux.reason, None);

    assert!(tun_gate_for(HostPlatform::Android).ready);
    assert!(tun_gate_for(HostPlatform::Ios).ready);
}

/// TUN parameters with an explicit interface name (required at build time).
fn tun_template() -> LocalTemplate {
    LocalTemplate {
        tun: TunSettings {
            enabled: true,
            interface_name: Some("utun420".into()),
            ..TunSettings::default()
        },
        ..LocalTemplate::default()
    }
}

#[test]
fn diagnostic_intent_never_emits_tun_inbound_even_when_tun_enabled() {
    let template = LocalTemplate {
        tun: TunSettings {
            enabled: true,
            ..TunSettings::default()
        },
        ..LocalTemplate::default()
    };
    // A requested Tun config is rejected by the gate / interface-name checks on
    // non-green platforms, but Diagnostic must build identically everywhere.
    let cfg = build_runtime_json(&BuildInput {
        template: template.clone(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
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
    .expect("diagnostic build");
    assert_eq!(
        cfg["inbounds"].as_array().unwrap().len(),
        1,
        "tun.enabled=true must not add a tun inbound under Diagnostic intent"
    );
    assert_eq!(cfg["inbounds"][0]["type"], "mixed");

    let direct =
        build_direct_only_config(&template, CaptureIntent::Diagnostic, HostPlatform::MacOs)
            .expect("diagnostic direct-only");
    assert_eq!(direct["inbounds"].as_array().unwrap().len(), 1);
    validate_config_for_intent(&cfg, CaptureIntent::Diagnostic).expect("structural check");
}

#[test]
fn tun_config_has_both_inbounds_and_locked_shape() {
    let cfg = build_runtime_json(&BuildInput {
        template: tun_template(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect("tun build");
    validate_config_for_intent(&cfg, CaptureIntent::Tun).expect("structural check");

    let inbounds = cfg["inbounds"].as_array().unwrap();
    assert_eq!(inbounds.len(), 2, "mixed + tun");
    assert_eq!(inbounds[0]["type"], "mixed");
    assert_eq!(inbounds[0]["tag"], "mixed-in");

    let tun = &inbounds[1];
    assert_eq!(tun["type"], "tun");
    assert_eq!(tun["tag"], "tun-in");
    assert_eq!(tun["interface_name"], "utun420");
    assert_eq!(tun["address"][0], "172.19.0.1/30");
    assert_eq!(tun["address"][1], "fdfe:dcba:9876::1/126");
    assert_eq!(tun["mtu"], 9000);
    assert_eq!(
        tun["dns_mode"], "disabled",
        "macOS DNS is owned by the backend"
    );
    assert_eq!(tun["auto_route"], true);
    assert_eq!(tun["strict_route"], true);
    assert_eq!(tun["stack"], "gvisor");
    let excludes: Vec<&str> = tun["route_exclude_address"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        excludes,
        [
            "192.168.0.0/16",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "100.64.0.0/10",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "224.0.0.0/4",
            "255.255.255.255/32",
            "::1/128",
            "fe80::/10",
            "fc00::/7",
            "ff00::/8",
        ],
        "route_exclude_address must match the locked T0 shape"
    );
    assert_eq!(
        tun["loopback_address"],
        serde_json::json!(["127.0.0.1", "::1"])
    );
}

#[test]
fn tun_config_reserved_rules_precede_clash_mode_and_sniff_precedes_domain_rules() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = vec![
        json!({ "domain_suffix": ["keep.com"], "outbound": "direct" }),
        json!({ "domain_suffix": ["proxy.com"], "outbound": "a" }),
    ];
    let cfg = build_runtime_json(&BuildInput {
        template: tun_template(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect("tun build");
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        9,
        "4 reserved + 1 dns hijack + 2 clash_mode + 2 subscription rules"
    );

    assert_eq!(rules[0]["process_name"][0], "ice-box");
    assert_eq!(rules[0]["outbound"], "direct");
    assert_eq!(rules[1]["action"], "hijack-dns");
    assert_eq!(rules[1]["port"][0], 53);
    assert_eq!(rules[2]["ip_is_private"], true);
    assert_eq!(rules[2]["outbound"], "direct");
    assert_eq!(rules[3]["ip_cidr"][0], "127.0.0.0/8");
    assert_eq!(rules[4]["action"], "sniff");
    assert_eq!(rules[5]["clash_mode"], "global");
    assert_eq!(rules[6]["clash_mode"], "direct");
    assert_eq!(rules[7]["domain_suffix"][0], "keep.com");
    assert_eq!(rules[8]["domain_suffix"][0], "proxy.com");

    // Global mode must never bypass the reserved rules: the clash_mode rule
    // still targets the proxy while the control path stays direct.
    assert_eq!(rules[5]["outbound"], "proxy");
}

#[test]
fn tun_config_works_for_every_proxy_mode_and_direct_only_keeps_tun() {
    for mode in [ProxyMode::Rule, ProxyMode::Global, ProxyMode::Direct] {
        let template = LocalTemplate {
            proxy_mode: mode,
            ..tun_template()
        };
        let cfg = build_runtime_json(&BuildInput {
            template: template.clone(),
            profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Tun,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        })
        .expect("tun build per mode");
        validate_config_for_intent(&cfg, CaptureIntent::Tun).expect("structural check");
        assert_eq!(
            cfg["experimental"]["clash_api"]["default_mode"],
            clash_mode_name(mode)
        );

        let direct = build_direct_only_config(&template, CaptureIntent::Tun, HostPlatform::MacOs)
            .expect("tun direct-only per mode");
        validate_config_for_intent(&direct, CaptureIntent::Tun)
            .expect("direct-only Tun keeps the tun inbound");
        let rules = direct["route"]["rules"].as_array().unwrap();
        assert_eq!(rules[0]["process_name"][0], "ice-box");
        assert_eq!(rules[1]["action"], "hijack-dns");
        assert_eq!(
            clash_rules(&direct),
            [("global", "direct"), ("direct", "direct")]
        );
    }
}

#[test]
fn tun_config_requires_interface_name_at_build_time() {
    let template = LocalTemplate {
        tun: TunSettings {
            enabled: true,
            interface_name: None,
            ..TunSettings::default()
        },
        ..LocalTemplate::default()
    };
    let err = build_runtime_config(&BuildInput {
        template: template.clone(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect_err("interface name required");
    assert!(matches!(err, ConfigError::TunInvalid(_)));
    assert!(build_direct_only_config(&template, CaptureIntent::Tun, HostPlatform::MacOs).is_err());
}

#[test]
fn tun_config_rejects_invalid_mtu_and_address_at_build_time() {
    let bad_mtu = LocalTemplate {
        tun: TunSettings {
            mtu: 576,
            interface_name: Some("utun420".into()),
            ..TunSettings::default()
        },
        ..tun_template()
    };
    let err = build_runtime_config(&BuildInput {
        template: bad_mtu,
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect_err("bad mtu");
    assert!(matches!(err, ConfigError::TunInvalid(_)));

    let bad_addr = LocalTemplate {
        tun: TunSettings {
            ipv6_address: "10.0.0.1/24".into(),
            interface_name: Some("utun420".into()),
            ..TunSettings::default()
        },
        ..tun_template()
    };
    assert!(build_direct_only_config(&bad_addr, CaptureIntent::Tun, HostPlatform::MacOs).is_err());
}

#[test]
fn tun_intent_generates_linux_tun_inbound_with_green_gate() {
    let template = LocalTemplate {
        tun: TunSettings {
            enabled: true,
            interface_name: Some("icebox0".into()),
            ..TunSettings::default()
        },
        ..LocalTemplate::default()
    };
    let built = build_runtime_config(&BuildInput {
        template: template.clone(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::Linux,
    })
    .expect("linux tun gate is green");
    let built_json = serde_json::to_value(&built).unwrap();
    let tun = built_json["inbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "tun")
        .expect("linux tun inbound");
    assert_eq!(tun["interface_name"], "icebox0");
    assert_eq!(tun["dns_mode"], "disabled");
    assert!(build_direct_only_config(&template, CaptureIntent::Tun, HostPlatform::Linux).is_ok());
}

#[test]
fn windows_reserved_rules_put_port_53_hijack_first_and_reject_the_tun_peer() {
    // The locked Windows shape (`docs/tun.md`): IPv4 port-53 hijack first
    // (`protocol: dns` does not fire in time on Windows), process bypass,
    // sniff, then the TUN sub-ranges rejected BEFORE `ip_is_private` can
    // loop them back into the core (#4455). No post-sniff `protocol: dns`
    // hijack: that path feeds STUN/mDNS/LLMNR into the DNS engine (#4199).
    // UDP 443 (QUIC/HTTP3) is rejected with the default ICMP method because
    // UDP user traffic is broken under the Windows shape; a silent
    // `block`/`drop` black-holes HTTP/3 and Chrome/Edge never fall back to
    // the proven IPv4 TCP path.
    let tun = TunSettings {
        dns_hijack: false, // Windows always emits the hijack rules
        ..TunSettings::default()
    };
    let rules = tun_reserved_rules_for(&tun, true);
    assert_eq!(rules.len(), 7);
    assert_eq!(rules[0]["action"], "hijack-dns");
    assert_eq!(rules[0]["port"][0], 53);
    assert_eq!(rules[0]["ip_version"], 4);
    assert_eq!(rules[1]["process_name"][0], "ice-box");
    let win_procs: Vec<&str> = rules[1]["process_name"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(
        win_procs.contains(&"ice-box.exe") && win_procs.contains(&"sing-box.exe"),
        "Windows process bypass must match .exe executable names: {win_procs:?}"
    );
    assert_eq!(rules[1]["inbound"], json!(["tun-in"]));
    assert_eq!(rules[1]["outbound"], "direct");
    assert!(
        rules
            .iter()
            .all(|r| r.get("protocol") != Some(&json!("dns"))),
        "post-sniff protocol-dns hijack must not be emitted: {rules:?}"
    );
    let reject = &rules[2];
    assert_eq!(reject["action"], "reject");
    assert_eq!(reject["method"], "drop");
    let cidrs: Vec<&str> = reject["ip_cidr"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c.as_str())
        .collect();
    assert_eq!(
        cidrs,
        vec!["172.19.0.0/30", "fdfe:dcba:9876::/126"],
        "peer-reject covers the TUN sub-ranges derived from the addresses"
    );
    let quic = &rules[3];
    assert_eq!(quic["network"], "udp");
    assert_eq!(quic["port"][0], 443);
    assert_eq!(quic["action"], "reject");
    assert!(
        quic.get("method").is_none() && quic.get("outbound").is_none(),
        "default reject (ICMP) — not drop/block, so HTTP/3 fails fast"
    );
    assert_eq!(rules[4]["ip_is_private"], true);
    assert_eq!(rules[5]["ip_cidr"][0], "127.0.0.0/8");
    assert_eq!(rules[6]["action"], "sniff");

    let generic = tun_reserved_rules_for(&tun, false);
    assert_eq!(generic.len(), 4, "macOS/generic shape is unchanged");
    assert_eq!(generic[0]["inbound"], json!(["tun-in"]));
    assert_eq!(generic[0]["process_name"][0], "ice-box");
    assert!(
        generic.iter().all(|r| r["action"] != "reject"),
        "no peer-reject rule in the generic shape"
    );
}

#[test]
fn windows_tun_runtime_config_emits_ipv4_port_53_hijack_without_protocol_dns() {
    let template = LocalTemplate {
        tun: TunSettings {
            enabled: true,
            interface_name: Some("Wintun".into()),
            ..TunSettings::default()
        },
        ..LocalTemplate::default()
    };
    let cfg = build_runtime_json(&BuildInput {
        template,
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::Windows,
    })
    .expect("windows tun build");
    let inbounds = cfg["inbounds"].as_array().unwrap();
    assert_eq!(
        inbounds[1]["dns_mode"], "native",
        "Windows keeps adapter DNS without sing-box WFP port-53 blocks"
    );
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert_eq!(rules[0]["action"], "hijack-dns");
    assert_eq!(rules[0]["ip_version"], 4);
    assert_eq!(rules[0]["port"][0], 53);
    assert!(
        rules
            .iter()
            .all(|r| r.get("protocol") != Some(&json!("dns"))),
        "protocol-dns hijack must not appear in the Windows TUN config"
    );
}

#[test]
fn validate_config_for_intent_rejects_intent_mismatch_everywhere() {
    // Platform-neutral structural checks: hand-built JSON, no builder gate.
    let mixed_only = json!({
        "inbounds": [ { "type": "mixed", "tag": "mixed-in" } ],
        "outbounds": [ { "type": "direct", "tag": "direct" } ],
    });
    let mixed_tun = json!({
        "inbounds": [
            { "type": "mixed", "tag": "mixed-in" },
            { "type": "tun", "tag": "tun-in" }
        ],
        "outbounds": [ { "type": "direct", "tag": "direct" } ],
    });
    let tun_only = json!({
        "inbounds": [ { "type": "tun", "tag": "tun-in" } ],
        "outbounds": [ { "type": "direct", "tag": "direct" } ],
    });
    let two_tun = json!({
        "inbounds": [
            { "type": "mixed", "tag": "mixed-in" },
            { "type": "tun", "tag": "tun-in" },
            { "type": "tun", "tag": "tun-in-2" }
        ],
        "outbounds": [ { "type": "direct", "tag": "direct" } ],
    });

    validate_config_for_intent(&mixed_only, CaptureIntent::Diagnostic).expect("mixed-only");
    validate_config_for_intent(&mixed_tun, CaptureIntent::Tun).expect("mixed+tun");

    assert!(
        matches!(
            validate_config_for_intent(&mixed_tun, CaptureIntent::Diagnostic),
            Err(ConfigError::Invalid(_))
        ),
        "Diagnostic must never carry a tun inbound"
    );
    assert!(
        matches!(
            validate_config_for_intent(&mixed_only, CaptureIntent::Tun),
            Err(ConfigError::Invalid(_))
        ),
        "a Mixed-only config must never be handed to a TUN activation"
    );
    assert!(
        matches!(
            validate_config_for_intent(&tun_only, CaptureIntent::Tun),
            Err(ConfigError::Invalid(_))
        ),
        "Tun config must keep the mixed inbound"
    );
    assert!(
        matches!(
            validate_config_for_intent(&two_tun, CaptureIntent::Tun),
            Err(ConfigError::Invalid(_))
        ),
        "exactly one tun inbound"
    );
}

#[test]
fn build_input_serde_preserves_capture_intent_and_defaults_to_diagnostic() {
    let value = serde_json::to_value(BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .expect("serialize");
    assert_eq!(value["capture_intent"], "tun");

    let legacy = serde_json::json!({
        "template": LocalTemplate::default(),
        "profile": NormalizedProfile::from_nodes_only(vec![socks("a")]),
        "selected_tag": null,
        "geoip_rule_set_dir": null,
        "group_selections": {},
        "rule_overrides": {},
    });
    let parsed: BuildInput = serde_json::from_value(legacy).expect("legacy input");
    assert_eq!(parsed.capture_intent, CaptureIntent::Diagnostic);
    assert_eq!(parsed.platform, HostPlatform::MacOs);
    assert_eq!(parsed.template.tun, TunSettings::default());
}

fn guard_ctx() -> ice_config_guard::GuardContext {
    ice_config_guard::GuardContext {
        data_dir: std::env::temp_dir(),
        resources_dir: std::env::temp_dir(),
        log_output: None,
        cache_file_path: None,
        rule_set_staging_dir: None,
    }
}

fn assert_guard_unchanged(cfg: Value) {
    let before = cfg.clone();
    let mut after = cfg;
    ice_config_guard::sanitize_for_elevated_core(&mut after, &guard_ctx())
        .unwrap_or_else(|err| panic!("generated config rejected: {err}"));
    assert_eq!(before, after, "guard must not rewrite generated configs");
}

#[test]
fn generated_diagnostic_configs_pass_elevated_guard_unchanged() {
    let direct = build_direct_only_config(
        &LocalTemplate::default(),
        CaptureIntent::Diagnostic,
        HostPlatform::MacOs,
    )
    .expect("direct");
    assert_guard_unchanged(direct);

    let runtime = build_runtime_json(&build_input_from_nodes(
        LocalTemplate::default(),
        vec![socks("a"), socks("b")],
        None,
    ))
    .expect("runtime");
    assert!(runtime.get("endpoints").is_none());
    assert_guard_unchanged(runtime);
}

#[test]
fn mobile_ignores_diagnostic_intent_and_emits_tun() {
    for platform in [HostPlatform::Android, HostPlatform::Ios] {
        let cfg = build_direct_only_config(
            &LocalTemplate::default(),
            CaptureIntent::Diagnostic,
            platform,
        )
        .expect("mobile direct");
        let inbounds = cfg["inbounds"].as_array().expect("inbounds");
        assert_eq!(inbounds.len(), 1);
        assert_eq!(inbounds[0]["type"], "tun");
        assert_eq!(inbounds[0]["tag"], "tun-in");
        assert!(inbounds[0].get("interface_name").is_none());
        let excludes: Vec<&str> = inbounds[0]["route_exclude_address"]
            .as_array()
            .expect("route_exclude_address")
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        assert_eq!(
            excludes,
            [
                "192.168.0.0/16",
                "10.0.0.0/8",
                "172.16.0.0/12",
                "100.64.0.0/10",
                "127.0.0.0/8",
                "169.254.0.0/16",
                "224.0.0.0/4",
                "255.255.255.255/32",
                "::1/128",
                "fe80::/10",
                "fc00::/7",
                "ff00::/8",
            ]
        );
        assert!(inbounds[0].get("loopback_address").is_none());
        assert!(inbounds[0].get("exclude_package").is_none());
        assert_eq!(inbounds[0]["stack"], "gvisor");
        let rules = cfg["route"]["rules"].as_array().expect("rules");
        assert_eq!(rules[0]["action"], "sniff");
        assert_eq!(rules[1]["ip_cidr"][0], "172.19.0.2/32");
        assert_eq!(rules[1]["protocol"], "dns");
        assert_eq!(rules[1]["action"], "hijack-dns");
        assert_eq!(rules[2]["ip_is_private"], true);
        assert_eq!(rules[2]["outbound"], "direct");
        assert_eq!(rules[3]["ip_cidr"][0], "127.0.0.0/8");
        assert_eq!(rules[3]["outbound"], "direct");
        assert_eq!(rules[4]["protocol"], "dns");
        assert_eq!(rules[4]["action"], "hijack-dns");
        assert!(rules.iter().all(|rule| rule.get("process_name").is_none()));
        assert_eq!(cfg["dns"]["final"], "local");
        assert!(cfg.get("endpoints").is_none());
        assert!(cfg["log"].get("output").is_none());
    }
}

#[test]
fn mobile_core_logs_warnings_and_desktop_logs_connections() {
    let mut input = build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    for (platform, level) in [
        (HostPlatform::MacOs, "info"),
        (HostPlatform::Windows, "info"),
        (HostPlatform::Android, "warn"),
        (HostPlatform::Ios, "warn"),
    ] {
        input.platform = platform;
        let cfg = build_runtime_json(&input).expect("build");
        assert_eq!(cfg["log"]["level"], level, "{platform:?} with nodes");

        let direct = build_direct_only_config(
            &LocalTemplate::default(),
            CaptureIntent::Diagnostic,
            platform,
        )
        .expect("direct-only build");
        assert_eq!(direct["log"]["level"], level, "{platform:?} direct-only");
    }
}

#[test]
fn android_exclude_package_is_emitted_and_ios_ignores_it() {
    let mut input = build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    input.platform = HostPlatform::Android;
    input.tun_exclude_package = Some("com.yilongmusk.icebox".into());
    let cfg = build_runtime_json(&input).expect("android");
    assert_eq!(
        cfg["inbounds"][0]["exclude_package"][0],
        "com.yilongmusk.icebox"
    );
    assert!(cfg["inbounds"]
        .as_array()
        .unwrap()
        .iter()
        .all(|inbound| inbound["type"] != "mixed"));

    input.platform = HostPlatform::Ios;
    input.tun_exclude_package = Some("com.yilong-musk.icebox".into());
    let cfg = build_runtime_json(&input).expect("ios ignores a desktop-illegal id");
    assert!(cfg["inbounds"][0].get("exclude_package").is_none());

    input.platform = HostPlatform::Android;
    input.tun_exclude_package = Some("com.yilong-musk.icebox".into());
    assert!(build_runtime_config(&input).is_err());
}

#[test]
fn android_app_proxy_rules_precede_modes_and_stay_android_only() {
    let mut input = build_input_from_nodes(
        LocalTemplate::default(),
        vec![socks("a"), socks("b")],
        Some("a".into()),
    );
    input.platform = HostPlatform::Android;
    input
        .template
        .app_proxies
        .insert("com.example.browser".into(), AppProxyMode::Proxy);
    input
        .template
        .app_proxies
        .insert("com.example.bank".into(), AppProxyMode::Direct);
    input
        .template
        .app_proxies
        .insert("com.example.game".into(), AppProxyMode::Block);
    input
        .template
        .app_proxies
        .insert("com.example.default".into(), AppProxyMode::Follow);

    let cfg = build_runtime_json(&input).expect("android app rules");
    let rules = cfg["route"]["rules"].as_array().expect("rules");
    let app_rules: Vec<&Value> = rules
        .iter()
        .filter(|rule| rule.get("package_name").is_some())
        .collect();
    assert_eq!(app_rules.len(), 3, "follow emits no rule: {cfg}");
    assert_eq!(app_rules[0]["outbound"], "block");
    assert_eq!(app_rules[0]["package_name"], json!(["com.example.game"]));
    assert_eq!(app_rules[1]["outbound"], "direct");
    assert_eq!(app_rules[1]["package_name"], json!(["com.example.bank"]));
    assert_eq!(app_rules[2]["outbound"], "proxy");
    assert_eq!(app_rules[2]["package_name"], json!(["com.example.browser"]));

    let first_app = rules
        .iter()
        .position(|rule| rule.get("package_name").is_some())
        .unwrap();
    let first_mode = rules
        .iter()
        .position(|rule| rule.get("clash_mode").is_some())
        .unwrap();
    assert!(
        first_app < first_mode,
        "per-app choices must override the active clash mode"
    );

    input.platform = HostPlatform::Ios;
    let ios = build_runtime_json(&input).expect("ios ignores app rules");
    assert!(ios["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|rule| rule.get("package_name").is_none()));

    input.platform = HostPlatform::MacOs;
    let desktop = build_runtime_json(&input).expect("desktop ignores app rules");
    assert!(desktop["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|rule| rule.get("package_name").is_none()));
}

#[test]
fn direct_only_mobile_config_keeps_block_and_direct_app_rules() {
    let mut template = LocalTemplate::default();
    template
        .app_proxies
        .insert("com.example.game".into(), AppProxyMode::Block);
    template
        .app_proxies
        .insert("com.example.browser".into(), AppProxyMode::Proxy);
    let cfg = build_direct_only_config(&template, CaptureIntent::Diagnostic, HostPlatform::Android)
        .expect("direct-only app rules");
    let rules = cfg["route"]["rules"].as_array().expect("rules");
    let app_rules: Vec<&Value> = rules
        .iter()
        .filter(|rule| rule.get("package_name").is_some())
        .collect();
    assert_eq!(app_rules.len(), 2);
    assert_eq!(app_rules[0]["outbound"], "block");
    assert_eq!(app_rules[1]["outbound"], "direct");
}

#[test]
fn mobile_shared_root_sets_cache_and_log_and_desktop_ignores_it() {
    let root = PathBuf::from("/data/user/0/com.yilongmusk.icebox/files");
    let mut input = build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    input.platform = HostPlatform::Android;
    input.shared_root = Some(root.clone());
    let cfg = build_runtime_json(&input).expect("android shared root");
    assert_eq!(
        cfg["log"]["output"],
        root.join("sing-box.log").to_string_lossy().as_ref()
    );
    assert_eq!(cfg["experimental"]["cache_file"]["enabled"], true);
    assert_eq!(
        cfg["experimental"]["cache_file"]["path"],
        root.join("cache.db").to_string_lossy().as_ref()
    );

    input.platform = HostPlatform::MacOs;
    let cfg = build_runtime_json(&input).expect("desktop ignores shared root");
    assert!(cfg["log"].get("output").is_none());
    assert!(cfg["experimental"].get("cache_file").is_none());
    assert_eq!(cfg["inbounds"][0]["type"], "mixed");
}

#[test]
fn wireguard_node_becomes_an_endpoint() {
    let node = NormalizedOutbound {
        tag: "WG-01".into(),
        outbound: Arc::new(json!({
            "type": "wireguard",
            "tag": "WG-01",
            "server": "wg.example.xyz",
            "server_port": 443,
            "private_key": "privkey",
            "peer_public_key": "pubkey",
            "preshared_key": "psk",
            "reserved": [0, 1, 2],
            "local_address": ["10.0.0.1/32"],
            "mtu": 1420
        })),
    };
    let cfg = build_runtime_json(&build_input_from_nodes(
        LocalTemplate::default(),
        vec![node],
        None,
    ))
    .expect("wireguard");
    assert!(cfg["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .all(|outbound| outbound["type"] != "wireguard"));
    let endpoint = &cfg["endpoints"][0];
    assert_eq!(endpoint["type"], "wireguard");
    assert_eq!(endpoint["tag"], "WG-01");
    assert_eq!(endpoint["address"][0], "10.0.0.1/32");
    assert_eq!(endpoint["private_key"], "privkey");
    assert_eq!(endpoint["mtu"], 1420);
    assert!(endpoint.get("local_address").is_none());
    assert!(endpoint.get("server").is_none());
    assert_eq!(endpoint["peers"][0]["address"], "wg.example.xyz");
    assert_eq!(endpoint["peers"][0]["port"], 443);
    assert_eq!(endpoint["peers"][0]["public_key"], "pubkey");
    assert_eq!(endpoint["peers"][0]["pre_shared_key"], "psk");
    assert_eq!(endpoint["peers"][0]["reserved"], json!([0, 1, 2]));
    assert_eq!(
        endpoint["peers"][0]["allowed_ips"],
        json!(["0.0.0.0/0", "::/0"])
    );
    let proxy = cfg["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "proxy")
        .expect("proxy selector");
    assert!(proxy["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tag| tag == "WG-01"));
    assert_guard_unchanged(cfg);

    let bare = NormalizedOutbound {
        tag: "WG-bare".into(),
        outbound: Arc::new(json!({
            "type": "wireguard",
            "tag": "WG-bare",
            "server": "1.2.3.4",
            "server_port": 51820,
            "private_key": "priv",
            "peer_public_key": "pub"
        })),
    };
    let cfg = build_runtime_json(&build_input_from_nodes(
        LocalTemplate::default(),
        vec![bare],
        None,
    ))
    .expect("default address");
    assert_eq!(cfg["endpoints"][0]["address"][0], "10.0.0.2/32");
    assert!(cfg["endpoints"][0].get("mtu").is_none());
}

#[test]
fn build_mobile_config_rejects_desktop_platforms() {
    let input = build_input_from_nodes(LocalTemplate::default(), vec![socks("a")], None);
    let err = build_mobile_config(&input).expect_err("desktop");
    assert!(matches!(err, ConfigError::Invalid(_)));
}

#[test]
fn share_singbox_config_is_a_portable_document() {
    let shared = share_singbox_config(&NormalizedProfile {
        nodes: vec![NormalizedOutbound::new(
            "n1",
            json!({
                "type": "vmess",
                "tag": "n1",
                "server": "1.2.3.4",
                "uuid": "real-uuid"
            }),
        )],
        groups: Vec::new(),
        route: NormalizedRoute {
            rules: vec![
                json!({"domain": ["example.com"], "outbound": "proxy"}),
                json!({"geoip": ["us"], "outbound": "direct"}),
                json!({"geosite": ["us"], "outbound": "direct"}),
                json!({"domain": ["missing.example"], "outbound": "gone"}),
            ],
            final_outbound: "proxy".into(),
            rule_sets: Vec::new(),
        },
        dns: Some(json!({
            "__ice_dns_listen": "127.0.0.1:53",
            "servers": [{"type": "local", "tag": "local"}],
            "final": "local"
        })),
        default_outbound: None,
        parse_stats: ProfileParseStats::default(),
    })
    .expect("share");
    let value: Value = serde_json::from_str(&shared).expect("json");
    assert!(value.get("inbounds").is_none());
    assert!(value.get("experimental").is_none());
    assert!(value.get("log").is_none());
    assert!(value.get("dns").unwrap().get("__ice_dns_listen").is_none());
    assert_eq!(value["route"]["default_domain_resolver"], "local");
    assert_eq!(value["route"]["auto_detect_interface"], true);
    assert_eq!(value["route"]["final"], "proxy");
    let rules = value["route"]["rules"].as_array().unwrap();
    assert!(rules.iter().any(|rule| rule["domain"][0] == "example.com"));
    assert!(rules.iter().any(|rule| rule_mentions_set(rule, "geoip-us")));
    assert!(rules
        .iter()
        .any(|rule| rule_mentions_set(rule, "geosite-us")));
    assert!(rules
        .iter()
        .all(|rule| rule.get("geoip").is_none() && rule.get("geosite").is_none()));
    assert!(rules
        .iter()
        .all(|rule| rule.get("outbound").and_then(|value| value.as_str()) != Some("gone")));
    let sets = value["route"]["rule_set"].as_array().unwrap();
    assert!(sets.iter().any(|set| {
        set["tag"] == "geoip-us"
            && set["type"] == "remote"
            && set["url"]
                .as_str()
                .unwrap()
                .contains("Loyalsoldier/geoip/release/srs/us.srs")
    }));
    assert!(sets.iter().any(|set| {
        set["tag"] == "geosite-us"
            && set["url"]
                .as_str()
                .unwrap()
                .contains("sing-geosite/rule-set/geosite-us.srs")
    }));
    let tags: Vec<&str> = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|outbound| outbound["tag"].as_str())
        .collect();
    assert!(tags.contains(&"n1"));
    assert!(tags.contains(&"proxy"));
    assert!(tags.contains(&"direct"));
    assert!(tags.contains(&"block"));
    let node = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "n1")
        .unwrap();
    assert_eq!(node["uuid"], "real-uuid");

    let grouped = share_singbox_config(&NormalizedProfile {
        nodes: vec![socks("n1")],
        groups: vec![NormalizedOutbound::new(
            "G",
            json!({"type": "selector", "tag": "G", "outbounds": ["n1"]}),
        )],
        route: NormalizedRoute {
            rules: Vec::new(),
            final_outbound: "G".into(),
            rule_sets: Vec::new(),
        },
        dns: None,
        default_outbound: Some("G".into()),
        parse_stats: ProfileParseStats::default(),
    })
    .expect("grouped");
    let grouped: Value = serde_json::from_str(&grouped).unwrap();
    assert!(grouped["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .all(|outbound| outbound["tag"] != "proxy"));
    assert_eq!(grouped["route"]["final"], "G");

    let wireguard = share_singbox_config(&NormalizedProfile::from_nodes_only(vec![
        NormalizedOutbound::new(
            "wg",
            json!({
                "type": "wireguard",
                "tag": "wg",
                "server": "1.2.3.4",
                "server_port": 51820,
                "private_key": "priv",
                "peer_public_key": "pub"
            }),
        ),
    ]))
    .expect("wireguard");
    let wireguard: Value = serde_json::from_str(&wireguard).unwrap();
    assert!(wireguard["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .all(|outbound| outbound["type"] != "wireguard"));
    assert_eq!(wireguard["endpoints"][0]["type"], "wireguard");
    assert_eq!(wireguard["endpoints"][0]["private_key"], "priv");

    let empty = share_singbox_config(&NormalizedProfile::from_nodes_only(vec![]));
    assert!(matches!(empty, Err(ConfigError::EmptyOutbounds)));

    let with_local_set = share_singbox_config(&NormalizedProfile {
        nodes: vec![socks("n1")],
        groups: Vec::new(),
        route: NormalizedRoute {
            rules: vec![
                json!({"domain": ["example.com"], "outbound": "proxy"}),
                json!({"rule_set": ["us"], "outbound": "direct"}),
                json!({"domain": ["also.example"], "rule_set": ["us"]}),
            ],
            final_outbound: "proxy".into(),
            rule_sets: vec![json!({
                "type": "local",
                "tag": "us",
                "format": "binary",
                "path": "/var/lib/ice-box/geoip/us.srs"
            })],
        },
        dns: None,
        default_outbound: None,
        parse_stats: ProfileParseStats::default(),
    })
    .expect("share without local rule sets");
    assert!(
        !with_local_set.contains("cn.srs"),
        "local rule set path must not leave the machine"
    );
    let with_local_set: Value = serde_json::from_str(&with_local_set).unwrap();
    assert!(with_local_set["route"].get("rule_set").is_none());
    let kept = with_local_set["route"]["rules"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["domain"][0], "example.com");

    // This function does not rename. Given a profile that still has a node
    // tagged `proxy` (a direct call, or a sing-box body shared from the raw
    // document), that node keeps its name and the injected selector takes the
    // next free tag. Clash and URI shares pass the already-renamed profile,
    // so the node is `proxy-2` and the selector is `proxy`.
    let named_proxy = share_singbox_config(&NormalizedProfile::from_nodes_only(vec![
        socks("proxy"),
        socks("n2"),
    ]))
    .expect("node named proxy");
    let named_proxy: Value = serde_json::from_str(&named_proxy).unwrap();
    let outbounds = named_proxy["outbounds"].as_array().unwrap();
    let tags: Vec<&str> = outbounds
        .iter()
        .filter_map(|outbound| outbound["tag"].as_str())
        .collect();
    let mut unique = tags.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        tags.len(),
        unique.len(),
        "share tags must be unique: {tags:?}"
    );
    let selectors: Vec<_> = outbounds
        .iter()
        .filter(|outbound| outbound["type"] == "selector")
        .collect();
    assert_eq!(selectors.len(), 1);
    assert_ne!(selectors[0]["tag"], "proxy");
    assert!(selectors[0]["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|member| member == "proxy"));
    let node = outbounds
        .iter()
        .find(|outbound| outbound["tag"] == "proxy")
        .unwrap();
    assert_eq!(node["type"], "socks");
}

/// Clash and URI export the profile after reserved tags are renamed. The node
/// is already `proxy-2`, so the injected selector takes the free tag `proxy`.
#[test]
fn share_of_a_renamed_flat_profile_uses_proxy_for_the_selector() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("proxy"), socks("jp")]);
    crate::rename_reserved_outbounds(&mut profile);
    let shared = share_singbox_config(&profile).expect("share renamed profile");
    let value: Value = serde_json::from_str(&shared).unwrap();
    let tags: Vec<&str> = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|outbound| outbound["tag"].as_str())
        .collect();
    assert!(tags.contains(&"proxy-2"));
    assert!(tags.contains(&"jp"));
    assert!(tags.contains(&"direct"));
    assert!(tags.contains(&"block"));
    assert!(tags.contains(&"proxy"));
    let selector = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["type"] == "selector")
        .expect("selector");
    assert_eq!(selector["tag"], "proxy");
    assert!(selector["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|member| member == "proxy-2"));
    let node = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "proxy-2")
        .unwrap();
    assert_eq!(node["type"], "socks");
}

fn rule_mentions_set(rule: &Value, tag: &str) -> bool {
    match &rule["rule_set"] {
        Value::String(value) => value == tag,
        Value::Array(items) => items.iter().any(|item| item.as_str() == Some(tag)),
        _ => false,
    }
}

#[test]
fn share_singbox_document_keeps_remote_sets_endpoints_and_dns() {
    let shared = share_singbox_document(
        r#"{
            "log": {"level": "info", "output": "/tmp/sing-box.log"},
            "inbounds": [{"type": "mixed", "tag": "in", "listen": "127.0.0.1", "listen_port": 2080}],
            "experimental": {"clash_api": {"external_controller": "127.0.0.1:9090", "secret": "s"}},
            "dns": {
                "servers": [
                    {"type": "local", "tag": "local"},
                    {"type": "hosts", "tag": "hosts", "path": "/etc/hosts"},
                    {"tag": "quad9", "address": "tls://9.9.9.9"}
                ],
                "rules": [
                    {"rule_set": "geosite-us", "server": "local"},
                    {"rule_set": "missing", "server": "local"}
                ],
                "final": "local"
            },
            "outbounds": [
                {"type": "vless", "tag": "n1", "server": "1.1.1.1", "server_port": 443, "uuid": "u"},
                {"type": "selector", "tag": "proxy", "outbounds": ["n1", "wg", "direct"], "default": "n1"},
                {"type": "direct", "tag": "direct"},
                {"type": "block", "tag": "block"},
                {"type": "dns", "tag": "dns-out"}
            ],
            "endpoints": [
                {
                    "type": "wireguard",
                    "tag": "wg",
                    "private_key": "priv",
                    "address": ["10.0.0.2/32"],
                    "peers": [{"address": "1.2.3.4", "port": 51820, "public_key": "pub"}]
                }
            ],
            "route": {
                "final": "proxy",
                "auto_detect_interface": true,
                "find_process": true,
                "rules": [
                    {"protocol": "dns", "outbound": "dns-out"},
                    {"rule_set": "geosite-us", "outbound": "direct"},
                    {"rule_set": ["geoip-us"], "outbound": "direct"},
                    {"geoip": ["us"], "outbound": "direct"},
                    {"domain": ["keep.example"], "outbound": "proxy"},
                    {"inbound": ["in"], "outbound": "direct"},
                    {"rule_set": "local-set", "outbound": "direct"}
                ],
                "rule_set": [
                    {"type": "remote", "tag": "geosite-us", "format": "binary", "url": "https://cdn.example/geosite-us.srs", "download_detour": "proxy"},
                    {"type": "remote", "tag": "geoip-us", "format": "binary", "url": "https://cdn.example/geoip-us.srs"},
                    {"type": "local", "tag": "local-set", "format": "binary", "path": "/var/lib/ice-box/local.srs"}
                ]
            }
        }"#,
    )
    .expect("share document");
    assert!(!shared.contains("/tmp/sing-box.log"));
    assert!(!shared.contains("/etc/hosts"));
    assert!(!shared.contains("local.srs"));
    assert!(!shared.contains("127.0.0.1:9090"));
    let value: Value = serde_json::from_str(&shared).unwrap();
    assert!(value.get("inbounds").is_none());
    assert!(value.get("log").is_none());
    assert!(value.get("experimental").is_none());
    assert_eq!(value["endpoints"][0]["tag"], "wg");
    assert_eq!(value["endpoints"][0]["private_key"], "priv");
    let tags: Vec<&str> = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|outbound| outbound["tag"].as_str())
        .collect();
    assert!(tags.contains(&"n1"));
    assert!(tags.contains(&"dns-out"));
    assert!(tags.contains(&"proxy"));
    assert!(tags.contains(&"direct"));
    let dns_servers = value["dns"]["servers"].as_array().unwrap();
    assert!(dns_servers.iter().any(|server| server["tag"] == "local"));
    assert!(dns_servers.iter().any(|server| server["tag"] == "quad9"));
    assert!(dns_servers.iter().all(|server| server["type"] != "hosts"));
    let dns_rules = value["dns"]["rules"].as_array().unwrap();
    assert_eq!(dns_rules.len(), 1);
    assert_eq!(dns_rules[0]["rule_set"], "geosite-us");
    let rules = value["route"]["rules"].as_array().unwrap();
    assert!(rules
        .iter()
        .any(|rule| rule["protocol"] == "dns" && rule["outbound"] == "dns-out"));
    assert!(rules
        .iter()
        .any(|rule| rule_mentions_set(rule, "geosite-us")));
    assert!(rules.iter().any(|rule| rule["domain"][0] == "keep.example"));
    assert!(rules.iter().all(|rule| rule.get("inbound").is_none()));
    assert!(rules
        .iter()
        .all(|rule| !rule_mentions_set(rule, "local-set")));
    let sets = value["route"]["rule_set"].as_array().unwrap();
    assert!(sets.iter().any(|set| {
        set["tag"] == "geosite-us" && set["url"] == "https://cdn.example/geosite-us.srs"
    }));
    assert!(sets
        .iter()
        .any(|set| set["tag"] == "geoip-us" && set["url"] == "https://cdn.example/geoip-us.srs"));
    assert!(sets.iter().all(|set| set["tag"] != "local-set"));
    assert_eq!(value["route"]["find_process"], true);
    assert_eq!(value["route"]["final"], "proxy");
}

fn rule_mentions_set_deep(rule: &Value, tag: &str) -> bool {
    if rule_mentions_set(rule, tag) {
        return true;
    }
    rule.get("rules")
        .and_then(|value| value.as_array())
        .is_some_and(|rules| rules.iter().any(|child| rule_mentions_set_deep(child, tag)))
}

fn rule_has_private(rule: &Value) -> bool {
    rule.get("ip_is_private").and_then(|value| value.as_bool()) == Some(true)
        || rule
            .get("rules")
            .and_then(|value| value.as_array())
            .is_some_and(|rules| rules.iter().any(rule_has_private))
}

fn assert_no_legacy_geo_fields(value: &Value) {
    match value {
        Value::Object(map) => {
            assert!(map.get("geoip").is_none(), "legacy geoip left in {value}");
            assert!(
                map.get("geosite").is_none(),
                "legacy geosite left in {value}"
            );
            for child in map.values() {
                assert_no_legacy_geo_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_no_legacy_geo_fields(child);
            }
        }
        _ => {}
    }
}

#[test]
fn share_rewrites_dns_geo_rules_and_keeps_inverted_predicates() {
    let shared = share_singbox_document(
        r#"{
            "dns": {
                "servers": [
                    {"type": "local", "tag": "local"},
                    {"type": "hosts", "tag": "static", "predefined": {"example.com": "1.2.3.4"}},
                    {"type": "hosts", "tag": "file", "path": "/etc/hosts"},
                    {"type": "hosts", "tag": "both", "path": "/etc/hosts", "predefined": {"a.com": "9.9.9.9"}}
                ],
                "rules": [
                    {"geosite": ["us"], "server": "local"},
                    {"geoip": "private", "server": "local"},
                    {"geosite": ["google"], "server": "missing"}
                ],
                "final": "local"
            },
            "outbounds": [
                {"type": "socks", "tag": "hk", "server": "1.1.1.1", "server_port": 1},
                {"type": "wireguard", "tag": "broken", "server": "1.1.1.1", "server_port": 1},
                {
                    "type": "selector",
                    "tag": "proxy",
                    "outbounds": ["broken", "hk", "direct"],
                    "default": "broken"
                }
            ],
            "route": {
                "final": "proxy",
                "rules": [
                    {"geoip": ["!us"], "outbound": "proxy"},
                    {"geoip": ["private", "us"], "invert": true, "outbound": "direct"},
                    {
                        "type": "logical",
                        "mode": "and",
                        "outbound": "direct",
                        "rules": [
                            {"domain_suffix": ["example.com"]},
                            {"geoip": ["private", "us"]}
                        ]
                    }
                ]
            }
        }"#,
    )
    .expect("share");
    assert!(
        !shared.contains("geoip-!"),
        "bang code became a filename: {shared}"
    );
    assert!(!shared.contains("/etc/hosts"));
    let value: Value = serde_json::from_str(&shared).unwrap();
    assert_no_legacy_geo_fields(&value);

    let dns_servers = value["dns"]["servers"].as_array().unwrap();
    assert!(dns_servers.iter().any(|server| server["tag"] == "static"));
    assert!(dns_servers.iter().all(|server| server["tag"] != "file"));
    let both = dns_servers
        .iter()
        .find(|server| server["tag"] == "both")
        .expect("inline hosts kept");
    assert!(both.get("path").is_none());
    assert_eq!(both["predefined"]["a.com"], "9.9.9.9");

    let dns_rules = value["dns"]["rules"].as_array().unwrap();
    assert!(dns_rules
        .iter()
        .any(|rule| { rule["server"] == "local" && rule_mentions_set_deep(rule, "geosite-us") }));
    assert!(dns_rules.iter().any(|rule| {
        rule["server"] == "local"
            && rule.get("ip_is_private").and_then(|v| v.as_bool()) == Some(true)
    }));
    assert!(dns_rules.iter().all(|rule| rule["server"] != "missing"));

    let rules = value["route"]["rules"].as_array().unwrap();
    let bang = rules
        .iter()
        .find(|rule| rule["outbound"] == "proxy")
        .expect("inverted country rule");
    assert_eq!(bang["rule_set"], "geoip-us");
    assert_eq!(bang["invert"], true);
    let inverted = rules
        .iter()
        .find(|rule| rule["invert"] == true && rule["type"] == "logical" && rule["mode"] == "or")
        .expect("inverted private-or-country rule");
    assert_eq!(inverted["outbound"], "direct");
    assert!(rule_has_private(inverted));
    assert!(rule_mentions_set_deep(inverted, "geoip-us"));
    assert!(inverted["rules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|child| child.get("invert").is_none()));
    let combined = rules
        .iter()
        .find(|rule| rule["type"] == "logical" && rule["mode"] == "and")
        .expect("domain and geo rule");
    let children = combined["rules"].as_array().unwrap();
    assert!(children
        .iter()
        .any(|child| child["domain_suffix"][0] == "example.com"));
    assert!(children.iter().any(|child| {
        child["type"] == "logical"
            && child["mode"] == "or"
            && rule_has_private(child)
            && rule_mentions_set_deep(child, "geoip-us")
    }));

    let sets = value["route"]["rule_set"].as_array().unwrap();
    assert!(sets.iter().any(|set| {
        set["tag"] == "geoip-us" && set["url"].as_str().unwrap().ends_with("/srs/us.srs")
    }));
    assert!(sets.iter().any(|set| {
        set["tag"] == "geosite-us" && set["url"].as_str().unwrap().ends_with("/geosite-us.srs")
    }));

    let proxy = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "proxy")
        .unwrap();
    assert_eq!(proxy["outbounds"], json!(["hk", "direct"]));
    assert_eq!(proxy["default"], "hk");
    assert!(value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|outbound| outbound["tag"] == "direct" && outbound["type"] == "direct"));
}

#[test]
fn example_minimal_direct_passes_elevated_guard() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let raw = std::fs::read_to_string(repo.join("configs/examples/minimal-direct.json"))
        .expect("example");
    let cfg: Value = serde_json::from_str(&raw).expect("json");
    assert_guard_unchanged(cfg);
}

#[test]
#[ignore = "requires ICE_BOX_SINGBOX_BIN pointing at the pinned sing-box binary"]
fn generated_configs_pass_pinned_core_check() {
    let bin = std::env::var_os("ICE_BOX_SINGBOX_BIN")
        .expect("set ICE_BOX_SINGBOX_BIN to the pinned sing-box binary");
    let dir = std::env::temp_dir().join(format!(
        "ice-box-core-check-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();

    let profile = || Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")]));
    // Optional on-disk rule-set files. The checkout does not ship any.
    let bundled_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/bundled-rule-sets/rule-set");
    let mut bundled_geo = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    bundled_geo.route.rules = vec![
        json!({ "geosite": ["category-ads-all"], "action": "reject" }),
        json!({ "geosite": ["us"], "outbound": "direct" }),
        json!({ "geosite": ["geolocation-!us"], "outbound": "a" }),
        json!({ "geoip": ["us"], "outbound": "direct" }),
    ];
    // Same shape as the built-in split DNS for rule-less subscriptions.
    bundled_geo.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "udp", "tag": "edge-dns", "server": "9.9.9.9", "server_port": 53 },
        ],
        "rules": [{ "geosite": ["us"], "server": "edge-dns" }],
        "final": "local",
    }));
    let mut legacy = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    legacy.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "ip_is_private": true, "server": "local" },
        ],
        "final": "local",
    }));
    let mut fakeip = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    fakeip.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [{ "query_type": ["A", "AAAA"], "server": "fakeip" }],
        "final": "local",
    }));
    let source_set_path = dir.join("custom-ip.json");
    fs::write(
        &source_set_path,
        br#"{"version":3,"rules":[{"ip_cidr":["10.0.0.0/8"]}]}"#,
    )
    .unwrap();
    let mut legacy_rule_set = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    legacy_rule_set.route.rule_sets = vec![json!({
        "type": "local",
        "tag": "custom-ip",
        "format": "source",
        "path": source_set_path,
    })];
    legacy_rule_set.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "rule_set": ["custom-ip"], "server": "local" },
        ],
        "final": "local",
    }));
    let hysteria2 = NormalizedProfile::from_nodes_only(vec![
        NormalizedOutbound {
            tag: "hy2-pinned".into(),
            outbound: Arc::new(json!({
                "type": "hysteria2",
                "server": "hy2.example",
                "server_port": 443,
                "password": "secret",
                "tls": { "enabled": true, "insecure": true },
            })),
        },
        NormalizedOutbound {
            tag: "hy2-standard".into(),
            outbound: Arc::new(json!({
                "type": "hysteria2",
                "server": "hy2.example",
                "server_port": 443,
                "password": "secret",
                "tls": { "enabled": true, "server_name": "hy2.example" },
            })),
        },
    ]);
    // Issue #114: subscription tags colliding with the app-owned built-ins are
    // renamed at parse time; the core must accept the result. Built directly
    // here (not through a parser) so the shape is pinned even if a loader
    // regresses.
    let mut colliding = NormalizedProfile::from_nodes_only(vec![
        socks("proxy"),
        socks("direct"),
        socks("block"),
        socks("dns"),
        socks("jp"),
    ]);
    crate::rename_reserved_outbounds(&mut colliding);
    colliding.route.rules = vec![
        json!({ "domain_suffix": ["a.example"], "outbound": "direct" }),
        json!({ "domain_suffix": ["b.example"], "outbound": "proxy-2" }),
    ];
    colliding.route.final_outbound = "proxy".into();

    let cases = vec![
        (
            "diagnostic-macos",
            build_direct_only_config(
                &LocalTemplate::default(),
                CaptureIntent::Diagnostic,
                HostPlatform::MacOs,
            )
            .expect("diagnostic"),
        ),
        (
            "tun-macos",
            build_runtime_json(&BuildInput {
                template: tun_template(),
                profile: profile(),
                selected_tag: None,
                geoip_rule_set_dir: None,
                rule_set_cache_dir: None,
                group_selections: GroupSelections::new(),
                rule_overrides: RuleOverrides::default(),
                capture_intent: CaptureIntent::Tun,
                tun_exclude_package: None,
                shared_root: None,
                platform: HostPlatform::MacOs,
            })
            .expect("macos tun"),
        ),
        (
            "tun-windows",
            build_runtime_json(&BuildInput {
                template: LocalTemplate {
                    tun: TunSettings {
                        enabled: true,
                        interface_name: Some("Wintun".into()),
                        ..TunSettings::default()
                    },
                    ..LocalTemplate::default()
                },
                profile: profile(),
                selected_tag: None,
                geoip_rule_set_dir: None,
                rule_set_cache_dir: None,
                group_selections: GroupSelections::new(),
                rule_overrides: RuleOverrides::default(),
                capture_intent: CaptureIntent::Tun,
                tun_exclude_package: None,
                shared_root: None,
                platform: HostPlatform::Windows,
            })
            .expect("windows tun"),
        ),
        (
            "fakeip-modern",
            build_runtime_json(&BuildInput {
                template: LocalTemplate {
                    ipv6: true,
                    ..LocalTemplate::default()
                },
                profile: Arc::new(fakeip),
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
            .expect("fakeip"),
        ),
        (
            "fakeip-legacy-dns",
            build_runtime_json(&BuildInput {
                template: LocalTemplate {
                    ipv6: true,
                    ..LocalTemplate::default()
                },
                profile: Arc::new(legacy),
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
            .expect("legacy dns"),
        ),
        (
            "legacy-source-rule-set",
            build_runtime_json(&BuildInput {
                template: LocalTemplate {
                    ipv6: true,
                    ..LocalTemplate::default()
                },
                profile: Arc::new(legacy_rule_set),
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
            .expect("legacy source rule-set dns"),
        ),
        (
            "hysteria2",
            build_runtime_json(&BuildInput {
                template: LocalTemplate::default(),
                profile: Arc::new(hysteria2),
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
            .expect("hysteria2"),
        ),
        (
            "renamed-reserved-tags",
            build_runtime_json(&BuildInput {
                template: LocalTemplate::default(),
                profile: Arc::new(colliding),
                selected_tag: Some("jp".into()),
                geoip_rule_set_dir: None,
                rule_set_cache_dir: None,
                group_selections: GroupSelections::new(),
                rule_overrides: RuleOverrides::default(),
                capture_intent: CaptureIntent::Diagnostic,
                tun_exclude_package: None,
                shared_root: None,
                platform: HostPlatform::MacOs,
            })
            .expect("renamed reserved tags"),
        ),
        (
            "bundled-geosite",
            build_runtime_json(&BuildInput {
                template: LocalTemplate::default(),
                profile: Arc::new(bundled_geo),
                selected_tag: None,
                geoip_rule_set_dir: Some(bundled_dir.clone()),
                rule_set_cache_dir: None,
                group_selections: GroupSelections::new(),
                rule_overrides: RuleOverrides::default(),
                capture_intent: CaptureIntent::Diagnostic,
                tun_exclude_package: None,
                shared_root: None,
                platform: HostPlatform::MacOs,
            })
            .expect("bundled geosite"),
        ),
        (
            "mobile-android",
            build_direct_only_config(
                &LocalTemplate::default(),
                CaptureIntent::Diagnostic,
                HostPlatform::Android,
            )
            .expect("android"),
        ),
    ];

    for (name, cfg) in cases {
        let path = dir.join(format!("{name}.json"));
        fs::write(&path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        let output = std::process::Command::new(&bin)
            .arg("check")
            .arg("-c")
            .arg(&path)
            .output()
            .expect("run sing-box check");
        assert!(
            output.status.success(),
            "{name} rejected by pinned core:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn generated_tun_configs_pass_the_elevated_guard() {
    let dir = std::env::temp_dir().join(format!(
        "ice-box-elevated-guard-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let ctx = ice_config_guard::GuardContext {
        data_dir: dir.clone(),
        resources_dir: dir.clone(),
        log_output: None,
        cache_file_path: None,
        rule_set_staging_dir: None,
    };

    for (platform, interface) in [
        (HostPlatform::MacOs, "utun420"),
        (HostPlatform::Windows, "Wintun"),
    ] {
        let mut cfg = build_runtime_json(&BuildInput {
            template: LocalTemplate {
                tun: TunSettings {
                    enabled: true,
                    interface_name: Some(interface.into()),
                    ..TunSettings::default()
                },
                ..LocalTemplate::default()
            },
            profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Tun,
            tun_exclude_package: None,
            shared_root: None,
            platform,
        })
        .expect("tun build");
        ice_config_guard::sanitize_for_elevated_core(&mut cfg, &ctx).expect("elevated guard");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hysteria2_self_signed_nodes_keep_the_pre_1_14_handshake() {
    let node = |tag: &str, tls: Value| NormalizedOutbound {
        tag: tag.into(),
        outbound: Arc::new(json!({
            "type": "hysteria2",
            "server": format!("{tag}.example"),
            "server_port": 443,
            "tls": tls,
        })),
    };
    let profile = NormalizedProfile::from_nodes_only(vec![
        node("pinned", json!({ "enabled": true, "insecure": true })),
        node(
            "standard",
            json!({ "enabled": true, "server_name": "standard.example" }),
        ),
    ]);
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .expect("hysteria2 build");

    let outbounds = cfg["outbounds"].as_array().unwrap();
    let pinned = outbounds
        .iter()
        .find(|outbound| outbound["tag"] == "pinned")
        .unwrap();
    assert_eq!(pinned["disable_chrome_parrot"], true);
    let standard = outbounds
        .iter()
        .find(|outbound| outbound["tag"] == "standard")
        .unwrap();
    assert!(standard.get("disable_chrome_parrot").is_none());
}

#[test]
fn share_config_keeps_hysteria2_handshake_compat() {
    let shared = share_singbox_config(&NormalizedProfile::from_nodes_only(vec![
        NormalizedOutbound::new(
            "hy2",
            json!({
                "type": "hysteria2",
                "server": "hy2.example",
                "server_port": 443,
                "password": "secret",
                "tls": { "enabled": true, "insecure": true }
            }),
        ),
    ]))
    .expect("share");
    let value: Value = serde_json::from_str(&shared).expect("json");
    let node = value["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "hy2")
        .expect("hy2 outbound");
    assert_eq!(node["disable_chrome_parrot"], true);
}

#[test]
fn share_config_reconciles_legacy_dns_rules() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15" },
            { "type": "local", "tag": "local" },
        ],
        "rules": [
            { "query_type": ["A", "AAAA"], "server": "fakeip" },
            { "ip_is_private": true, "server": "local" },
        ],
        "final": "local",
    }));

    let shared = share_singbox_config(&profile).expect("share");
    let value: Value = serde_json::from_str(&shared).expect("json");
    let rules = value["dns"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().all(|rule| rule.get("query_type").is_none()),
        "legacy blocks must not keep query_type in an exported document: {rules:?}"
    );
    assert!(rules.iter().any(|rule| rule["ip_is_private"] == true));
}

#[test]
fn share_config_ignores_rule_level_strategy_in_legacy_dns_split() {
    // The runtime build drops the legacy rule-level `strategy` before deciding
    // between legacy and modern DNS mode. The copy path must classify the same
    // block identically instead of rejecting a config the app itself runs.
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "local", "tag": "remote" },
        ],
        "rules": [
            { "strategy": "ipv4_only", "domain": ["example.com"], "server": "local" },
            { "match_response": true, "ip_cidr": ["10.0.0.0/8"], "server": "remote" },
        ],
        "final": "local",
    }));

    let shared =
        share_singbox_config(&profile).expect("rule-level strategy must not block the copy");
    let value: Value = serde_json::from_str(&shared).expect("json");
    let rules = value["dns"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().all(|rule| rule.get("strategy").is_none()),
        "the exported document must not keep the legacy rule-level strategy: {rules:?}"
    );
    assert!(rules
        .iter()
        .any(|rule| rule.get("domain") == Some(&json!(["example.com"]))));
    assert!(rules.iter().any(|rule| rule["match_response"] == true));
}

#[test]
fn share_config_rejects_mixed_legacy_and_response_dns_rules() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [{ "type": "local", "tag": "local" }],
        "rules": [
            { "match_response": true, "ip_cidr": ["10.0.0.0/8"], "server": "local" },
            { "ip_is_private": true, "server": "local" },
        ],
        "final": "local",
    }));

    let err = share_singbox_config(&profile).expect_err("mixed DNS modes must not export");
    assert!(
        err.to_string().contains("legacy address filters"),
        "unexpected error: {err}"
    );
}

// --- App-downloaded rule-sets -------------------------------------------------

const DOWNLOAD_URL: &str = "https://rules.example/ru.srs";

fn build_with_downloads(
    bundled: &std::path::Path,
    cache: &std::path::Path,
    rules: Vec<Value>,
    rule_sets: Vec<Value>,
) -> Value {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rules = rules;
    profile.route.rule_sets = rule_sets;
    build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: Some(bundled.to_path_buf()),
        rule_set_cache_dir: Some(cache.to_path_buf()),
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap()
}

fn cache_file(cache: &std::path::Path, url: &str) -> std::path::PathBuf {
    let path = crate::rule_set_cache_path(cache, url);
    fs::write(&path, br#"{"version":1,"rules":[{"domain":"x.ru"}]}"#).unwrap();
    path
}

#[test]
fn download_set_uses_the_cached_copy_as_source_json() {
    let bundled = temp_rule_set_dir("dl-bundled", &[]);
    let cache = temp_rule_set_dir("dl-cache", &[]);
    let path = cache_file(&cache, DOWNLOAD_URL);
    let cfg = build_with_downloads(
        &bundled,
        &cache,
        vec![json!({ "rule_set": ["ru"], "outbound": "direct" })],
        vec![json!({ "type": "download", "tag": "ru", "url": DOWNLOAD_URL })],
    );
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    assert_eq!(
        sets,
        &vec![json!({
            "type": "local", "tag": "ru", "format": "source",
            "path": path.to_string_lossy(),
        })]
    );
    assert!(cfg["route"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["rule_set"] == json!(["ru"])));
    let _ = fs::remove_dir_all(&bundled);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn download_set_falls_back_to_its_bundled_copy_then_drops() {
    let bundled = temp_rule_set_dir("dl-fallback", &["geosite-us.srs"]);
    let cache = temp_rule_set_dir("dl-fallback-cache", &[]);
    let url = "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-us.srs";
    let cfg = build_with_downloads(
        &bundled,
        &cache,
        vec![
            json!({ "rule_set": ["us"], "outbound": "direct" }),
            json!({ "rule_set": ["ru"], "outbound": "direct" }),
        ],
        vec![
            json!({ "type": "download", "tag": "us", "url": url, "bundled": "geosite-us" }),
            json!({ "type": "download", "tag": "ru", "url": DOWNLOAD_URL }),
        ],
    );
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    assert_eq!(sets.len(), 1, "ru has no file yet: {sets:?}");
    assert_eq!(sets[0]["tag"], "us");
    assert_eq!(sets[0]["format"], "binary");
    assert_eq!(
        sets[0]["path"],
        Value::String(bundled.join("geosite-us.srs").to_string_lossy().into())
    );
    let rules = serde_json::to_string(&cfg["route"]["rules"]).unwrap();
    assert!(
        !rules.contains("\"ru\""),
        "rule needing ru is dropped: {rules}"
    );
    let _ = fs::remove_dir_all(&bundled);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn unbundled_geosite_code_resolves_to_its_downloaded_upstream() {
    let bundled = temp_rule_set_dir("dl-geo", &["geosite-us.srs"]);
    let cache = temp_rule_set_dir("dl-geo-cache", &[]);
    let url = crate::upstream_url_for_name("geosite-category-ru").unwrap();
    let path = cache_file(&cache, &url);
    let cfg = build_with_downloads(
        &bundled,
        &cache,
        vec![json!({ "geosite": ["us", "category-ru"], "outbound": "direct" })],
        vec![],
    );
    let sets = cfg["route"]["rule_set"].as_array().unwrap();
    let ru = sets
        .iter()
        .find(|s| s["tag"] == "geosite-category-ru")
        .expect("downloaded category");
    assert_eq!(ru["format"], "source");
    assert_eq!(ru["path"], Value::String(path.to_string_lossy().into()));
    let cn = sets.iter().find(|s| s["tag"] == "geosite-us").unwrap();
    assert_eq!(cn["format"], "binary");
    let _ = fs::remove_dir_all(&bundled);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn dns_rule_on_a_missing_download_set_is_dropped() {
    let bundled = temp_rule_set_dir("dns-missing", &[]);
    let cache = temp_rule_set_dir("dns-missing-cache", &[]);
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.route.rule_sets = vec![json!({ "type": "download", "tag": "ru", "url": DOWNLOAD_URL })];
    profile.dns = Some(json!({
        "servers": [
            { "type": "udp", "tag": "remote", "server": "8.8.8.8" },
            { "type": "local", "tag": "local" }
        ],
        "rules": [
            { "rule_set": "ru", "server": "local" },
            { "domain_suffix": ["example.org"], "server": "local" }
        ],
        "final": "remote"
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: Some(bundled.clone()),
        rule_set_cache_dir: Some(cache.clone()),
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Diagnostic,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::MacOs,
    })
    .unwrap();
    let dns_rules = serde_json::to_string(&cfg["dns"]["rules"]).unwrap();
    assert!(
        !dns_rules.contains("\"ru\""),
        "a DNS rule on an unavailable set would stop the core: {dns_rules}"
    );
    assert!(dns_rules.contains("example.org"), "{dns_rules}");
    let _ = fs::remove_dir_all(&bundled);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn route_geo_rule_with_rule_set_is_dropped_not_widened() {
    let bundled = temp_rule_set_dir("geo-and-set", &["geosite-us.srs"]);
    let cache = temp_rule_set_dir("geo-and-set-cache", &[]);
    let cfg = build_with_downloads(
        &bundled,
        &cache,
        vec![json!({ "geosite": "us", "rule_set": ["other"], "outbound": "direct" })],
        vec![],
    );
    let rules = serde_json::to_string(&cfg["route"]["rules"]).unwrap();
    assert!(!rules.contains("geosite-us"), "{rules}");
    let _ = fs::remove_dir_all(&bundled);
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn macos_tun_rewrites_local_dns_instead_of_following_system_dns() {
    let cfg = build_runtime_config_with_dot(
        &BuildInput {
            template: LocalTemplate {
                tun: TunSettings {
                    enabled: true,
                    interface_name: Some("utun200".into()),
                    ..TunSettings::default()
                },
                ..LocalTemplate::default()
            },
            profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Tun,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        },
        TunDnsPlan::Direct(SelectedDot::fallback()),
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    let servers = cfg["dns"]["servers"].as_array().unwrap();
    assert!(servers.iter().all(|server| server["type"] != "local"));
    assert_eq!(servers[0]["type"], "tls");
    assert_eq!(servers[0]["server"], "1.1.1.1");
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");
}

#[test]
fn tun_without_a_genuine_resolver_sends_hijacked_dns_through_the_proxy() {
    let cfg = build_runtime_config_with_dot(
        &BuildInput {
            template: LocalTemplate {
                tun: TunSettings {
                    enabled: true,
                    interface_name: Some("utun200".into()),
                    ..TunSettings::default()
                },
                ..LocalTemplate::default()
            },
            profile: Arc::new(NormalizedProfile::from_nodes_only(vec![socks("a")])),
            selected_tag: None,
            geoip_rule_set_dir: None,
            rule_set_cache_dir: None,
            group_selections: GroupSelections::new(),
            rule_overrides: RuleOverrides::default(),
            capture_intent: CaptureIntent::Tun,
            tun_exclude_package: None,
            shared_root: None,
            platform: HostPlatform::MacOs,
        },
        TunDnsPlan::ViaProxy {
            bootstrap: vec!["223.5.5.5".into(), "127.0.0.1".into()],
        },
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    assert_eq!(cfg["dns"]["final"], "dns-proxy");
    let servers = cfg["dns"]["servers"].as_array().unwrap();
    assert!(servers.iter().all(|server| server["type"] != "local"));
    let bootstrap = servers
        .iter()
        .find(|server| server["tag"] == "dns-bootstrap")
        .unwrap();
    assert_eq!(bootstrap["server"], "223.5.5.5");
    assert!(bootstrap.get("detour").is_none());
    let proxy = servers
        .iter()
        .find(|server| server["tag"] == "dns-proxy")
        .unwrap();
    assert_eq!(proxy["detour"], "proxy");
    assert_eq!(proxy["server"], "1.1.1.1");
    assert_eq!(cfg["route"]["default_domain_resolver"], "dns-bootstrap");
}

#[test]
fn linux_tun_rewrites_local_dns_server_to_dot_and_sets_default_domain_resolver() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "local", "tag": "local" },
            { "type": "https", "tag": "remote", "server": "dns.google", "detour": "a", "domain_resolver": "local" }
        ],
        "rules": [
            { "domain_suffix": ["cn"], "server": "local" }
        ],
        "final": "remote"
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate {
            tun: TunSettings {
                enabled: true,
                interface_name: Some("icebox0".into()),
                ..TunSettings::default()
            },
            ..LocalTemplate::default()
        },
        profile: Arc::new(profile),
        selected_tag: None,
        geoip_rule_set_dir: None,
        rule_set_cache_dir: None,
        group_selections: GroupSelections::new(),
        rule_overrides: RuleOverrides::default(),
        capture_intent: CaptureIntent::Tun,
        tun_exclude_package: None,
        shared_root: None,
        platform: HostPlatform::Linux,
    })
    .unwrap();
    let servers = cfg["dns"]["servers"].as_array().unwrap();
    assert!(
        servers.iter().all(|s| s["type"] != "local"),
        "Linux TUN must not emit type: local DNS servers: {servers:?}"
    );
    let rewritten = servers.iter().find(|s| s["tag"] == "local").unwrap();
    assert_eq!(rewritten["type"], "tls");
    assert_eq!(rewritten["server"], SelectedDot::fallback().primary.address);
    assert_eq!(cfg["route"]["default_domain_resolver"], "local");
}

#[test]
fn strip_fakeip_aaaa_handles_logical_rules_and_numeric_type_28() {
    let mut dns = json!({
        "servers": [
            { "type": "fakeip", "tag": "fake", "inet4_range": "198.18.0.0/15" },
            { "type": "tls", "tag": "remote", "server": "1.1.1.1" }
        ],
        "rules": [
            {
                "type": "logical",
                "mode": "and",
                "rules": [{ "domain_suffix": ["example.com"] }],
                "server": "fake"
            },
            {
                "query_type": ["A", 28, "AAAA"],
                "server": "fake"
            }
        ],
        "final": "remote"
    });
    strip_fakeip_aaaa(&mut dns);
    let rules = dns["rules"].as_array().unwrap();
    assert_eq!(rules[0]["type"], "logical");
    assert!(
        rules[0].get("query_type").is_none(),
        "logical rule wrapper must not receive a top-level query_type: {}",
        rules[0]
    );
    let inner = rules[0]["rules"].as_array().unwrap();
    assert!(
        inner
            .iter()
            .any(|r| r.get("query_type") == Some(&json!(["A"]))),
        "AND logical rule must carry an inner A-only query_type rule: {inner:?}"
    );
    assert_eq!(rules[1]["query_type"], json!(["A"]));
}

#[test]
fn dangling_dns_refs_are_pruned_when_disallowed_server_types_are_stripped() {
    let mut profile = NormalizedProfile::from_nodes_only(vec![socks("a")]);
    profile.dns = Some(json!({
        "servers": [
            { "type": "hosts", "tag": "hosts-dns", "predefined": { "example.com": "1.2.3.4" } },
            { "type": "tls", "tag": "dot", "server": "dns.quad9.net", "domain_resolver": "hosts-dns" },
            { "type": "tls", "tag": "ip-dot", "server": "9.9.9.9" }
        ],
        "rules": [
            { "domain": ["example.com"], "server": "hosts-dns" },
            { "domain": ["keep.example"], "server": "dot" }
        ],
        "final": "hosts-dns"
    }));
    let cfg = build_runtime_json(&BuildInput {
        template: LocalTemplate::default(),
        profile: Arc::new(profile),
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
    .unwrap();
    let dns = &cfg["dns"];
    assert_eq!(dns["final"], "dot");
    let dot = dns["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["tag"] == "dot")
        .unwrap();
    assert_eq!(dot["domain_resolver"], "ip-dot");
    let rules = dns["rules"].as_array().unwrap();
    assert!(rules.iter().all(|r| r["server"] != "hosts-dns"));
    assert_eq!(cfg["route"]["default_domain_resolver"], "dot");
}

#[test]
fn strip_fakeip_aaaa_wraps_inverted_and_mixed_or_rules_outside_negation() {
    let mut dns = json!({
        "servers": [
            { "type": "fakeip", "tag": "fake", "inet4_range": "198.18.0.0/15" },
            { "type": "tls", "tag": "remote", "server": "1.1.1.1" }
        ],
        "rules": [
            { "domain_suffix": ["cn"], "invert": true, "server": "fake" },
            {
                "type": "logical",
                "mode": "and",
                "invert": true,
                "rules": [{ "domain_suffix": ["cn"] }],
                "server": "fake"
            },
            {
                "type": "logical",
                "mode": "or",
                "rules": [
                    { "domain_suffix": ["a.com"], "query_type": ["A", "AAAA"] },
                    { "domain_suffix": ["b.com"] }
                ],
                "server": "fake"
            }
        ],
        "final": "remote"
    });
    strip_fakeip_aaaa(&mut dns);
    let rules = dns["rules"].as_array().unwrap();
    for rule in rules {
        assert_eq!(rule["type"], "logical");
        assert_eq!(rule["mode"], "and");
        assert!(rule.get("invert").is_none());
        let inner = rule["rules"].as_array().unwrap();
        assert_eq!(inner[0], json!({ "query_type": ["A"] }));
    }
}

#[test]
fn default_domain_resolver_skips_unbootstrapped_domain_server_and_fakeip_final() {
    let dns = json!({
        "servers": [
            { "type": "https", "tag": "doh", "server": "dns.google" },
            { "type": "tls", "tag": "ip-dot", "server": "9.9.9.9" }
        ],
        "final": "doh"
    });
    assert_eq!(
        select_default_domain_resolver(&dns).as_deref(),
        Some("ip-dot")
    );

    let mut parsed_stripped = json!({
        "servers": [
            { "type": "fakeip", "tag": "fake", "inet4_range": "198.18.0.0/15" },
            { "type": "tls", "tag": "ip-dot", "server": "9.9.9.9" }
        ],
        "final": "hosts-dns"
    });
    prune_dangling_dns_refs(&mut parsed_stripped);
    assert_eq!(parsed_stripped["final"], "ip-dot");
}
