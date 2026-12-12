// SPDX-License-Identifier: GPL-3.0-or-later

//! Merge local template + subscription profile into a sing-box JSON config.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::atomic::write_bytes_atomic;
use crate::dot_resolver::{
    apply_selected_dot_anchor, dialed_server_value, windows_minimal_dns_block, ResolverDial,
    SelectedDot, TunDnsPlan, BUILTIN_DOT_ANCHOR_FIELD, FALLBACK_DOT_RESOLVERS,
};
use crate::is_loopback_host;
use crate::runtime_config::{prepared_outbound, RuntimeConfig};
use crate::selections::apply_group_selections;
use crate::settings::{clash_mode_name, AppProxyMode, TunSettings};
use crate::{tun_gate_for, BuildInput, CaptureIntent, HostPlatform, LocalTemplate};
use ice_types::{is_android_package_name, is_plausible_clash_api_secret};

/// Connection routes are INFO. The MCP `get_logs` tool shows those plus
/// important events unless asked for every line; the 20 MiB cap bounds disk.
const GENERATED_LOG_LEVEL: &str = "info";
/// The phone has no log reader: keep only warnings and errors, which is what an
/// exported log needs to diagnose a problem, and far less disk than one line
/// per connection.
const MOBILE_LOG_LEVEL: &str = "warn";

fn generated_log(platform: HostPlatform) -> Value {
    let level = if platform.is_mobile() {
        MOBILE_LOG_LEVEL
    } else {
        GENERATED_LOG_LEVEL
    };
    json!({ "level": level, "timestamp": true })
}

/// Clash API listen + Bearer secret. `mode_list` must not be emitted — the
/// pinned core rejects it ("unknown field").
fn clash_api_block(template: &LocalTemplate) -> Value {
    json!({
        "external_controller": format!(
            "{}:{}",
            template.clash_api_listen, template.clash_api_port
        ),
        "secret": template.clash_api_secret,
        "default_mode": clash_mode_name(template.proxy_mode),
    })
}

/// Per-app route rules for the Android VPN.
///
/// Explicit choices must override both the subscription rule set and the
/// active clash mode, so callers insert these rules after the reserved capture
/// rules and before the `clash_mode` rules. Packages are grouped by target to
/// keep a long selection a handful of rules. Non-Android platforms ignore the
/// map; a `follow` entry never emits a rule.
fn app_proxy_rules(
    proxies: &std::collections::BTreeMap<String, AppProxyMode>,
    proxy_target: &str,
    platform: HostPlatform,
) -> Vec<Value> {
    if platform != HostPlatform::Android || proxies.is_empty() {
        return Vec::new();
    }
    let mut proxy = Vec::new();
    let mut direct = Vec::new();
    let mut block = Vec::new();
    for (package, mode) in proxies {
        if !is_android_package_name(package) {
            continue;
        }
        match mode {
            AppProxyMode::Follow => {}
            AppProxyMode::Proxy => proxy.push(package.clone()),
            AppProxyMode::Direct => direct.push(package.clone()),
            AppProxyMode::Block => block.push(package.clone()),
        }
    }
    let mut rules = Vec::new();
    for (packages, outbound) in [(block, "block"), (direct, "direct"), (proxy, proxy_target)] {
        if packages.is_empty() {
            continue;
        }
        rules.push(json!({ "package_name": packages, "outbound": outbound }));
    }
    rules
}

pub fn build_direct_only_config(
    template: &LocalTemplate,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
) -> Result<Value, ConfigError> {
    build_direct_only_config_with_dot(template, capture_intent, platform, SelectedDot::fallback())
}

/// [`build_direct_only_config`] using an explicit DNS-over-TLS selection.
///
/// Non-Windows builds ignore `dot`. Windows uses it for the minimal DoT block.
pub fn build_direct_only_config_with_dot(
    template: &LocalTemplate,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
    dot: SelectedDot,
) -> Result<Value, ConfigError> {
    build_direct_only_config_with(template, capture_intent, platform, None, None, dot)
}

/// Direct-only config with the mobile extras desktop callers leave unset.
///
/// `tun_exclude_package` and `shared_root` are ignored unless `platform` is
/// Android or iOS.
fn build_direct_only_config_with(
    template: &LocalTemplate,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
    tun_exclude_package: Option<&str>,
    shared_root: Option<&Path>,
    dot: SelectedDot,
) -> Result<Value, ConfigError> {
    validate_template(template)?;
    prepare_capture(template, platform, capture_intent)?;

    let outbounds = vec![
        json!({"type": "direct", "tag": "direct"}),
        json!({"type": "block", "tag": "block"}),
    ];

    // Slice 4c: keep the `clash_mode` rules so a later reload to a real config keeps the
    // mode switch wired; without proxy outbounds every mode routes direct anyway. A desktop
    // `Tun` intent, and every mobile platform, prepend reserved bypass rules so the control
    // path stays direct even in direct-only fallback.
    let mut rules = Vec::new();
    prepend_capture_rules(&mut rules, &template.tun, platform, capture_intent);
    rules.extend(app_proxy_rules(&template.app_proxies, "direct", platform));
    rules.push(json!({ "clash_mode": "global", "outbound": "direct" }));
    rules.push(json!({ "clash_mode": "direct", "outbound": "direct" }));
    let mut route = json!({
        "final": "direct",
        "auto_detect_interface": true,
        "rules": rules,
        "default_domain_resolver": minimal_default_domain_resolver(platform, capture_intent),
    });

    let inbounds = capture_inbounds(template, platform, capture_intent, tun_exclude_package)?;
    let mut log = generated_log(platform);
    let mut experimental = json!({
        "clash_api": clash_api_block(template),
    });
    apply_shared_root(&mut log, &mut experimental, platform, shared_root);

    let mut dns = minimal_dns_block_for(platform, capture_intent, dot);
    apply_dns_strategy(&mut dns, &mut route, template, capture_intent, platform);

    let config = json!({
        "log": log,
        "dns": dns,
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": route,
        "experimental": experimental,
    });

    finish_value(&config, platform, capture_intent)?;
    Ok(config)
}

/// Mobile TUN config.
///
/// Desktop platforms are rejected. An empty profile falls back to the
/// direct-only mobile config, matching the desktop Start path. `shared_root`
/// may be absent; the caller that owns the shared directory sets it.
pub fn build_mobile_config(input: &BuildInput) -> Result<Value, ConfigError> {
    if !input.platform.is_mobile() {
        return Err(ConfigError::invalid(
            "mobile config requires HostPlatform::Android or HostPlatform::Ios",
        ));
    }
    if input.profile.nodes.is_empty() {
        return build_direct_only_config_with(
            &input.template,
            input.capture_intent,
            input.platform,
            input.tun_exclude_package.as_deref(),
            input.shared_root.as_deref(),
            SelectedDot::fallback(),
        );
    }
    Ok(build_runtime_config(input)?.to_json_value()?)
}

/// Validate listen ports before build.
pub fn validate_template(template: &LocalTemplate) -> Result<(), ConfigError> {
    if template.mixed_port < 1024 || template.clash_api_port < 1024 {
        return Err(ConfigError::invalid("port must be in 1024..=65535"));
    }
    if template.mixed_port == template.clash_api_port {
        return Err(ConfigError::invalid(
            "mixed port must differ from clash api port",
        ));
    }
    // With allow_lan the mixed inbound binds 0.0.0.0; the stored mixed_listen only
    // matters for loopback mode.
    if !template.allow_lan && !is_loopback_host(&template.mixed_listen) {
        return Err(ConfigError::invalid(
            "mixed_listen must be a loopback address",
        ));
    }
    if !is_loopback_host(&template.clash_api_listen) {
        return Err(ConfigError::invalid(
            "clash_api_listen must be a loopback address",
        ));
    }
    if !is_plausible_clash_api_secret(&template.clash_api_secret) {
        return Err(ConfigError::invalid(
            "clash_api_secret must be 16..=128 ASCII alphanumeric characters",
        ));
    }
    Ok(())
}

/// Minimal DNS block locked for v1 (sing-box 1.13+ local resolver).
///
/// Windows TUN (`docs/tun.md`): the OS-resolver-backed `local` server must not
/// be used — its queries dial the TUN peer and re-enter the engine — and UDP
/// upstreams are captured by the core's own TUN. The minimal block instead
/// ships two DoT resolvers. The builder applies the user's IPv6 switches
/// afterwards; Windows TUN forces `ipv4_only` (the pinned core's IPv6 path is
/// broken, #4178).
///
/// Windows without TUN (system proxy) keeps the `local` server: there is no
/// TUN peer to loop through, and pinning public DoT resolvers there strands the
/// node server names on port 853 whenever the network filters it.
pub fn minimal_dns_block(platform: HostPlatform) -> Value {
    minimal_dns_block_for(platform, CaptureIntent::Diagnostic, SelectedDot::fallback())
}

fn minimal_dns_block_for(platform: HostPlatform, intent: CaptureIntent, dot: SelectedDot) -> Value {
    if tun_avoids_local_dns(platform, intent) {
        windows_minimal_dns_block(dot)
    } else {
        local_dns_block()
    }
}

fn minimal_dns_block_for_plan(
    platform: HostPlatform,
    intent: CaptureIntent,
    plan: &TunDnsPlan,
) -> Value {
    match plan {
        TunDnsPlan::ViaProxy { .. } if intent == CaptureIntent::Tun => local_dns_block(),
        TunDnsPlan::Direct(dot) => minimal_dns_block_for(platform, intent, *dot),
        TunDnsPlan::ViaProxy { .. } => local_dns_block(),
    }
}

/// Whether this build must emit the Windows DoT DNS shape.
pub fn windows_tun_dns(platform: HostPlatform, intent: CaptureIntent) -> bool {
    platform.is_windows() && intent == CaptureIntent::Tun
}

/// Whether this TUN build must avoid `type: "local"` DNS.
///
/// Windows `local` dials the TUN peer and re-enters the engine; Linux `local`
/// queries `systemd-resolved` (`127.0.0.53`), whose process is not `sing-box`,
/// so its upstream UDP/53 enters TUN and hits `hijack-dns` in an infinite loop.
pub fn tun_avoids_local_dns(platform: HostPlatform, intent: CaptureIntent) -> bool {
    (platform.is_windows() || platform.is_linux()) && intent == CaptureIntent::Tun
}

/// Replace `type: "local"` servers with the probed DoT upstream on Linux TUN,
/// keeping every existing tag (`final`, `domain_resolver`, rules) valid.
fn rewrite_tun_local_dns(dns: &mut Value, dot: SelectedDot) {
    let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) else {
        return;
    };
    for server in servers.iter_mut() {
        if server.get("type").and_then(Value::as_str) != Some("local") {
            continue;
        }
        let tag = server
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("local")
            .to_string();
        *server = dialed_server_value(dot.primary, dot.primary_dial, &tag);
    }
}

/// Answer hijacked queries through the proxy, and keep one direct resolver
/// for proxy server names.
fn install_proxy_dns(dns: &mut Value, detour: &str, bootstrap: &[String]) {
    let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) else {
        return;
    };
    servers.retain(|server| server.get("type").and_then(Value::as_str) != Some("local"));
    if let Some(address) = bootstrap
        .iter()
        .find(|address| address.parse::<std::net::IpAddr>().is_ok())
    {
        let present = servers
            .iter()
            .any(|server| server.get("tag").and_then(Value::as_str) == Some("dns-bootstrap"));
        if !present {
            servers.insert(
                0,
                json!({
                    "type": "udp",
                    "tag": "dns-bootstrap",
                    "server": address,
                    "server_port": 53,
                }),
            );
        }
    }
    let present = servers
        .iter()
        .any(|server| server.get("tag").and_then(Value::as_str) == Some("dns-proxy"));
    if !present {
        let mut server =
            dialed_server_value(FALLBACK_DOT_RESOLVERS[0], ResolverDial::Tls, "dns-proxy");
        if let Some(object) = server.as_object_mut() {
            object.insert("detour".into(), json!(detour));
        }
        servers.push(server);
    }
    if let Some(object) = dns.as_object_mut() {
        object.insert("final".into(), json!("dns-proxy"));
    }
}

fn local_dns_block() -> Value {
    json!({
        "servers": [
            {
                "type": "local",
                "tag": "local"
            }
        ],
        "final": "local"
    })
}

/// The DNS strategy for this build.
///
/// The user's IPv6 switches win over a profile's own `dns.strategy`: off
/// pins `ipv4_only`; on uses `prefer_ipv4` unless "prefer IPv6" is also on.
/// Windows TUN stays `ipv4_only` — the pinned core's IPv6 DNS/hijack path is
/// broken (#4178) and the Windows hijack rule is IPv4-only by design.
pub(crate) fn effective_dns_strategy(
    template: &LocalTemplate,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
) -> &'static str {
    if !template.ipv6 || (platform.is_windows() && capture_intent == CaptureIntent::Tun) {
        "ipv4_only"
    } else if template.prefer_ipv6 {
        "prefer_ipv6"
    } else {
        "prefer_ipv4"
    }
}

/// Apply [`effective_dns_strategy`] to a DNS block and to any rule-level
/// strategy overrides carried by the profile.
///
/// sing-box 1.14 removed the legacy `strategy` DNS rule action option (it is
/// rejected when combined with `query_type` / `ip_version`). The build-wide
/// strategy already goes into `dns.strategy`, so the rule-level copies are
/// redundant: drop them instead of rewriting them. Route rules keep their
/// `strategy` (a route `resolve` action option, still supported).
fn apply_dns_strategy(
    dns: &mut Value,
    route: &mut Value,
    template: &LocalTemplate,
    capture_intent: CaptureIntent,
    platform: HostPlatform,
) {
    let strategy = effective_dns_strategy(template, capture_intent, platform);
    if let Some(obj) = dns.as_object_mut() {
        obj.insert("strategy".into(), json!(strategy));
    }
    remove_dns_rule_strategy(dns.get_mut("rules"));
    override_route_rule_strategy(route.get_mut("rules"), strategy);
}

/// Remove the legacy `strategy` DNS rule action option, including nested
/// logical rules. The top-level `dns.strategy` carries the same value.
///
/// Shared with the copy path: both must strip rule-level strategy before the
/// legacy/modern DNS classification, otherwise sing-box 1.14's legacy signal
/// depends on which path produced the document.
pub(crate) fn remove_dns_rule_strategy(rules: Option<&mut Value>) {
    let Some(rules) = rules.and_then(Value::as_array_mut) else {
        return;
    };
    for rule in rules {
        let Some(obj) = rule.as_object_mut() else {
            continue;
        };
        obj.remove("strategy");
        remove_dns_rule_strategy(obj.get_mut("rules"));
    }
}

/// Replace route-rule address-family choices with the build-wide strategy.
fn override_route_rule_strategy(rules: Option<&mut Value>, strategy: &str) {
    let Some(rules) = rules.and_then(Value::as_array_mut) else {
        return;
    };
    for rule in rules {
        let Some(obj) = rule.as_object_mut() else {
            continue;
        };
        if obj.contains_key("strategy") {
            obj.insert("strategy".into(), json!(strategy));
        }
    }
}

/// Reconcile a DNS block with sing-box 1.14's legacy/modern DNS split.
///
/// Returns whether the block is kept in legacy mode. A rule-set reference
/// without `match_response` forces legacy mode when `is_legacy_rule_set` says
/// the set is IP-only; inline address filters and `rule_set_ip_cidr_accept_empty`
/// always do. Modern-only features combined with any legacy signal make the
/// core reject the whole block, so that case is reported as a config error
/// instead of reaching the core.
///
/// When legacy mode wins, `query_type` / `ip_version` are stripped from every
/// rule (dropping rules that only carried those fields): keeping them would
/// make sing-box pick modern mode and reject the legacy filters.
pub(crate) fn reconcile_legacy_dns_rules(
    dns: &mut Value,
    is_legacy_rule_set: impl Fn(&str) -> bool,
) -> Result<bool, ConfigError> {
    let legacy_dns_rules = ice_config_guard::dns_rules_use_legacy_fields(dns);
    let legacy_dns_mode = legacy_dns_rules
        || ice_config_guard::dns_rules_reference_rule_set_without_match_response(
            dns,
            is_legacy_rule_set,
        );
    if legacy_dns_mode && ice_config_guard::dns_rules_use_features_that_disable_legacy_mode(dns) {
        return Err(ConfigError::invalid(
            "DNS rules combine legacy address filters with features that disable legacy DNS mode (match_response / evaluate / respond / race / speculative / disable_optimistic_cache); migrate the legacy rules to match_response",
        ));
    }
    if legacy_dns_mode {
        let removed = ice_config_guard::strip_dns_rule_address_family_fields(dns);
        if removed > 0 {
            tracing::warn!(
                removed,
                "removed DNS rule query_type/ip_version fields to keep the legacy DNS block valid"
            );
        }
    }
    Ok(legacy_dns_mode)
}

/// Drop `AAAA` from fake-ip DNS rules that target an IPv4-only fake-ip server.
///
/// The core answers AAAA with an empty success when `inet6_range` is absent, and
/// an IPv6 fake range inside `fc00::/7` never enters the TUN, so those answers
/// are unreachable. Letting AAAA reach a real resolver keeps `prefer_ipv6`
/// meaningful; A still gets the fake address. Rules without a `query_type` are
/// narrowed to A as well, or their AAAA queries still hit the transport.
fn is_aaaa_query_type(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("AAAA"))
        || value.as_u64() == Some(28)
}

fn strip_aaaa_from_rule_query_type(obj: &mut serde_json::Map<String, Value>) -> Option<bool> {
    let query_type = obj.get_mut("query_type")?;
    Some(match query_type {
        Value::Array(types) => {
            types.retain(|kind| !is_aaaa_query_type(kind));
            !types.is_empty()
        }
        Value::String(_) | Value::Number(_) => !is_aaaa_query_type(query_type),
        _ => true,
    })
}

fn is_rule_inverted(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("invert").and_then(Value::as_bool) == Some(true)
}

fn is_dns_rule_action_key(key: &str) -> bool {
    matches!(
        key,
        "action"
            | "server"
            | "strategy"
            | "disable_cache"
            | "rewrite_ttl"
            | "client_subnet"
            | "rcode"
            | "answer"
            | "ns"
            | "extra"
            | "method"
            | "no_drop"
    )
}

/// Wrap the matcher portion of `obj` inside `logical and([query_type=A, old_matcher])`
/// so `invert: true` and unconstrained `or` branches never match AAAA.
fn wrap_rule_matcher_with_query_type_a(obj: &mut serde_json::Map<String, Value>) {
    let matcher_keys: Vec<String> = obj
        .keys()
        .filter(|k| !is_dns_rule_action_key(k))
        .cloned()
        .collect();
    let mut inner = serde_json::Map::new();
    for key in matcher_keys {
        if let Some(val) = obj.remove(&key) {
            inner.insert(key, val);
        }
    }
    obj.insert("type".into(), json!("logical"));
    obj.insert("mode".into(), json!("and"));
    obj.insert(
        "rules".into(),
        json!([{ "query_type": ["A"] }, Value::Object(inner)]),
    );
}

fn strip_fakeip_aaaa_logical(obj: &mut serde_json::Map<String, Value>) -> bool {
    if is_rule_inverted(obj) {
        wrap_rule_matcher_with_query_type_a(obj);
        return true;
    }
    let is_or = obj
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.eq_ignore_ascii_case("or"));
    let Some(sub_rules) = obj.get_mut("rules").and_then(Value::as_array_mut) else {
        return true;
    };
    let mut any_excludes_aaaa = false;
    let mut all_exclude_aaaa = true;
    let mut drop_whole = false;
    sub_rules.retain_mut(|sub| {
        let Some(sub_obj) = sub.as_object_mut() else {
            all_exclude_aaaa = false;
            return true;
        };
        if is_rule_inverted(sub_obj) {
            // Never mutate inside a negated sub-rule; constrain outside instead.
            all_exclude_aaaa = false;
            return true;
        }
        if sub_obj.get("type").and_then(Value::as_str) == Some("logical") {
            let keep = strip_fakeip_aaaa_logical(sub_obj);
            if keep {
                any_excludes_aaaa = true;
            } else if !is_or {
                drop_whole = true;
            }
            return keep;
        }
        if let Some(keep) = strip_aaaa_from_rule_query_type(sub_obj) {
            if keep {
                any_excludes_aaaa = true;
            } else if !is_or {
                drop_whole = true;
            }
            return keep;
        }
        all_exclude_aaaa = false;
        true
    });
    if drop_whole || sub_rules.is_empty() {
        return false;
    }
    if is_or {
        if !all_exclude_aaaa {
            wrap_rule_matcher_with_query_type_a(obj);
        }
    } else if !any_excludes_aaaa {
        sub_rules.push(json!({ "query_type": ["A"] }));
    }
    true
}

fn strip_fakeip_aaaa(dns: &mut Value) {
    let v4_only_fakeip_tags: std::collections::HashSet<String> = dns
        .get("servers")
        .and_then(Value::as_array)
        .map(|servers| {
            servers
                .iter()
                .filter(|server| server.get("type").and_then(Value::as_str) == Some("fakeip"))
                .filter(|server| {
                    server
                        .get("inet6_range")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|range| !range.is_empty())
                        .is_none_or(fakeip_range_is_tun_excluded)
                })
                .filter_map(|server| server.get("tag").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if v4_only_fakeip_tags.is_empty() {
        return;
    }
    let Some(rules) = dns.get_mut("rules").and_then(Value::as_array_mut) else {
        return;
    };
    rules.retain_mut(|rule| {
        let targets_v4_only_fakeip = rule
            .get("server")
            .and_then(Value::as_str)
            .is_some_and(|tag| v4_only_fakeip_tags.contains(tag));
        if !targets_v4_only_fakeip {
            return true;
        }
        let Some(obj) = rule.as_object_mut() else {
            return true;
        };
        if is_rule_inverted(obj) {
            wrap_rule_matcher_with_query_type_a(obj);
            return true;
        }
        if obj.get("type").and_then(Value::as_str) == Some("logical") {
            return strip_fakeip_aaaa_logical(obj);
        }
        match strip_aaaa_from_rule_query_type(obj) {
            Some(keep) => keep,
            None => {
                obj.insert("query_type".into(), json!(["A"]));
                true
            }
        }
    });
}

/// Whether an IPv6 CIDR lies inside `fc00::/7`, the ULA prefix both TUN shapes
/// exclude from capture via `route_exclude_address` (desktop and mobile).
fn fakeip_range_is_tun_excluded(range: &str) -> bool {
    let Some((addr, prefix)) = range.split_once('/') else {
        return false;
    };
    let (Ok(addr), Ok(prefix)) = (
        addr.trim().parse::<std::net::Ipv6Addr>(),
        prefix.trim().parse::<u8>(),
    ) else {
        return false;
    };
    // `fc00::/7` is the first seven bits `1111110`; only a range at least that
    // specific can be fully inside it.
    (7..=128).contains(&prefix) && (u128::from(addr) >> 121) == 0b111_1110
}

/// Whether the DNS block contains a `local`-tagged server (required for
/// `route.default_domain_resolver` references).
pub(crate) fn dns_has_local_server(dns: &Value) -> bool {
    dns.get("servers")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .any(|s| s.get("tag").and_then(|v| v.as_str()) == Some("local"))
        })
        .unwrap_or(false)
}

/// `None` unless the profile sets a DNS `final` (the Windows route default).
fn dns_final_tag(dns: &Value) -> Option<String> {
    dns.get("final")
        .and_then(|v| v.as_str())
        .map(|tag| tag.to_string())
}

/// Whether the DNS server carries `tag`.
fn dns_server_has_tag(server: &Value, tag: &str) -> bool {
    server.get("tag").and_then(Value::as_str) == Some(tag)
}

/// Whether the DNS server is dialed through a proxy outbound: any `detour`
/// other than `direct` (a missing `detour` dials directly).
fn dns_server_has_proxy_dependency(server: &Value) -> bool {
    match server.get("detour") {
        None => false,
        Some(detour) => detour.as_str() != Some("direct"),
    }
}

/// Whether the DNS server answers arbitrary names from an upstream resolver.
///
/// The other allowed types answer from somewhere else — `local` (the OS
/// resolver, which on Windows re-enters the TUN), `fakeip` (synthetic
/// addresses) and `rcode` (a fixed error) — so none of them can resolve a
/// node's server domain as `route.default_domain_resolver`.
fn dns_server_resolves_upstream(server: &Value) -> bool {
    matches!(
        server.get("type").and_then(Value::as_str),
        Some("tls" | "https" | "h3" | "tcp" | "udp" | "quic")
    )
}

fn domain_resolver_tag(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.get("server").and_then(Value::as_str))
}

fn server_can_back_default_domain_resolver(server: &Value) -> bool {
    if !dns_server_resolves_upstream(server)
        || dns_server_has_proxy_dependency(server)
        || server_needs_bootstrap(server)
    {
        return false;
    }
    // Reject self-referencing `domain_resolver` which triggers a sing-box cycle FATAL.
    if let (Some(tag), Some(dr)) = (
        server.get("tag").and_then(Value::as_str),
        server.get("domain_resolver").and_then(domain_resolver_tag),
    ) {
        if tag == dr {
            return false;
        }
    }
    true
}

/// Select a directly-dialable `route.default_domain_resolver` tag when `local`
/// is absent or avoided (Windows/Linux TUN, or custom sing-box/Clash DNS blocks).
fn select_default_domain_resolver(dns: &Value) -> Option<String> {
    let servers = dns.get("servers").and_then(|v| v.as_array());
    if let Some(final_tag) = dns_final_tag(dns) {
        let Some(servers) = servers else {
            return Some(final_tag);
        };
        let final_server = servers.iter().find(|s| dns_server_has_tag(s, &final_tag));
        let final_is_usable = match final_server {
            None => true,
            Some(server) => server_can_back_default_domain_resolver(server),
        };
        if final_is_usable {
            return Some(final_tag);
        }
    }
    let servers = servers?;
    let direct_tag = servers.iter().find_map(|s| {
        let tag = s.get("tag").and_then(Value::as_str)?;
        server_can_back_default_domain_resolver(s).then_some(tag)
    });
    match direct_tag {
        Some(tag) => Some(tag.to_string()),
        None => {
            tracing::warn!(
                "no directly-dialable upstream DNS server; default_domain_resolver stays unset"
            );
            None
        }
    }
}

/// Collect tags of all DNS servers in `dns.servers`.
fn dns_server_tags(dns: &Value) -> HashSet<String> {
    dns.get("servers")
        .and_then(Value::as_array)
        .map(|servers| {
            servers
                .iter()
                .filter_map(|s| s.get("tag").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Drop rules and rewire `domain_resolver` / `final` references pointing at DNS
/// server tags that were stripped (at parse time or build time).
fn prune_dangling_dns_refs(dns: &mut Value) {
    let valid_tags = dns_server_tags(dns);
    if valid_tags.is_empty() {
        return;
    }
    let fallback_bootstrap: Option<String> = if valid_tags.contains("local") {
        Some("local".to_string())
    } else {
        dns.get("servers")
            .and_then(Value::as_array)
            .and_then(|servers| {
                servers.iter().find_map(|s| {
                    let tag = s.get("tag").and_then(Value::as_str)?;
                    let ip_hosted = s
                        .get("server")
                        .and_then(Value::as_str)
                        .is_some_and(|h| h.parse::<std::net::IpAddr>().is_ok());
                    (ip_hosted
                        && dns_server_resolves_upstream(s)
                        && !dns_server_has_proxy_dependency(s))
                    .then_some(tag.to_string())
                })
            })
    };
    if let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) {
        for server in servers.iter_mut() {
            let dangling = server
                .get("domain_resolver")
                .and_then(domain_resolver_tag)
                .is_some_and(|tag| !valid_tags.contains(tag));
            if !dangling {
                continue;
            }
            let self_tag = server
                .get("tag")
                .and_then(Value::as_str)
                .map(str::to_string);
            let ip_hosted = server
                .get("server")
                .and_then(Value::as_str)
                .is_some_and(|h| h.parse::<std::net::IpAddr>().is_ok());
            let replacement = if ip_hosted {
                None
            } else {
                fallback_bootstrap
                    .as_deref()
                    .filter(|fb| self_tag.as_deref() != Some(*fb))
            };
            if let Some(obj) = server.as_object_mut() {
                match (replacement, obj.get_mut("domain_resolver")) {
                    (Some(fb), Some(Value::Object(dr_obj))) => {
                        dr_obj.insert("server".into(), json!(fb));
                    }
                    (Some(fb), _) => {
                        obj.insert("domain_resolver".into(), json!(fb));
                    }
                    (None, _) => {
                        obj.remove("domain_resolver");
                    }
                }
            }
        }
    }
    if let Some(final_tag) = dns_final_tag(dns) {
        if !valid_tags.contains(&final_tag) {
            let replacement = dns
                .get("servers")
                .and_then(Value::as_array)
                .and_then(|servers| {
                    servers
                        .iter()
                        .find(|s| server_can_back_default_domain_resolver(s))
                        .or_else(|| {
                            servers.iter().find(|s| {
                                dns_server_resolves_upstream(s)
                                    && !dns_server_has_proxy_dependency(s)
                            })
                        })
                        .or_else(|| servers.iter().find(|s| dns_server_resolves_upstream(s)))
                        .and_then(|s| s.get("tag").and_then(Value::as_str).map(str::to_string))
                });
            if let (Some(obj), Some(new_final)) = (dns.as_object_mut(), replacement) {
                obj.insert("final".into(), json!(new_final));
            }
        }
    }
    fn prune_rules(rules: Option<&mut Value>, valid_tags: &HashSet<String>) {
        let Some(rules) = rules.and_then(Value::as_array_mut) else {
            return;
        };
        rules.retain_mut(|rule| {
            if let Some(tag) = rule.get("server").and_then(Value::as_str) {
                if !valid_tags.contains(tag) {
                    return false;
                }
            }
            prune_rules(rule.get_mut("rules"), valid_tags);
            true
        });
    }
    prune_rules(dns.get_mut("rules"), &valid_tags);
}

pub(crate) fn dns_block_is_usable(dns: &Value) -> bool {
    let Some(servers) = dns.get("servers").and_then(|v| v.as_array()) else {
        return false;
    };
    if servers.is_empty() {
        return false;
    }
    match dns_final_tag(dns) {
        Some(final_tag) => servers
            .iter()
            .any(|s| s.get("tag").and_then(Value::as_str) == Some(final_tag.as_str())),
        None => true,
    }
}

/// The route `default_domain_resolver` matching [`minimal_dns_block`]: `local`
/// everywhere except a Windows TUN capture, which has no `local` server.
fn minimal_default_domain_resolver(platform: HostPlatform, intent: CaptureIntent) -> String {
    if tun_avoids_local_dns(platform, intent) {
        "dns-remote-0".to_string()
    } else {
        "local".to_string()
    }
}

/// Whether `dns` is the Windows TUN shape this build must repair.
///
/// Two things break a system-proxy build on a network that filters 853: the
/// parser injects a marked IP anchor and points `final` at it, and UDP
/// upstreams are rewritten to DoT on 853. Either way there is no `local`
/// server and every node server name resolves through the filtered port.
///
/// A provider DoH resolver on 443 keeps its own `final` and is left alone.
fn is_tun_dot_dns_block(dns: &Value) -> bool {
    let Some(final_tag) = dns_final_tag(dns) else {
        return false;
    };
    dns.get("servers")
        .and_then(Value::as_array)
        .is_some_and(|servers| {
            servers.iter().any(|server| {
                dns_server_has_tag(server, &final_tag)
                    && (server_is_marked_dot_anchor(server) || is_dot_server(server))
            })
        })
}

fn server_is_marked_dot_anchor(server: &Value) -> bool {
    server
        .get(BUILTIN_DOT_ANCHOR_FIELD)
        .and_then(Value::as_bool)
        == Some(true)
}

/// Whether the server is DoT (`tls` on 853), the port the TUN shape pins.
fn is_dot_server(server: &Value) -> bool {
    server.get("type").and_then(Value::as_str) == Some("tls")
        && server.get("server_port").and_then(Value::as_u64) == Some(853)
}

/// Make sure a non-TUN Windows build can fall back to the OS resolver.
///
/// A cached profile parsed by an older build carries the Windows TUN DoT shape:
/// no `local` server, every upstream on port 853, and rules that the parser
/// pointed at the DoT anchor. Without a TUN peer those public resolvers are the
/// only path, so a network that filters 853 leaves every node server name
/// unresolved. Prepending `local` and moving `final` back to it restores the OS
/// path; the block's own servers still answer for rules that name them.
///
/// Only the 853-only shape is repaired ([`is_tun_dot_dns_block`]); a block that
/// already has a `local` server or keeps its own resolver is left alone.
fn ensure_local_dns_resolver(dns: &mut Value) {
    if dns_has_local_server(dns) || !is_tun_dot_dns_block(dns) {
        return;
    }
    let Some(previous_final) = dns_final_tag(dns) else {
        return;
    };
    let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) else {
        return;
    };
    // A domain-hosted server needs a bootstrap resolver. The TUN parse pointed
    // it at the DoT anchor, which is exactly the 853-only path being repaired.
    for server in servers.iter_mut() {
        if server.get("domain_resolver").and_then(Value::as_str) == Some(previous_final.as_str()) {
            if let Some(obj) = server.as_object_mut() {
                obj.insert("domain_resolver".into(), json!("local"));
            }
        }
    }
    servers.insert(0, json!({ "type": "local", "tag": "local" }));
    if let Some(obj) = dns.as_object_mut() {
        obj.insert("final".into(), json!("local"));
    }
    // Rules the TUN parse pointed at the DoT `final` are auto-generated
    // (fake-ip-filter suffixes); they follow the resolver that now owns
    // `final`. Nested `logical` rules are rewritten too.
    rewire_dns_rule_server(dns.get_mut("rules"), &previous_final);
}

/// Point every rule naming `tag` at `local`, including `logical` sub-rules.
fn rewire_dns_rule_server(rules: Option<&mut Value>, tag: &str) {
    let Some(rules) = rules.and_then(Value::as_array_mut) else {
        return;
    };
    for rule in rules.iter_mut() {
        if rule.get("server").and_then(Value::as_str) == Some(tag) {
            if let Some(obj) = rule.as_object_mut() {
                obj.insert("server".into(), json!("local"));
            }
        }
        rewire_dns_rule_server(rule.get_mut("rules"), tag);
    }
}

/// Drop the marked built-in DoT anchor from a non-TUN Windows block.
///
/// The parser injects the anchor because a TUN capture cannot use `local`. A
/// system-proxy build has no TUN peer: rewriting the anchor to the probed pair
/// would add the 853 endpoints this build just avoided, so the anchor is
/// removed. Anything that named it moves to `local`, and `local` is added when
/// the block still needs a bootstrap resolver at all.
fn strip_builtin_dot_anchor(dns: &mut Value) {
    let anchor_tags: Vec<String> = dns
        .get("servers")
        .and_then(Value::as_array)
        .map(|servers| {
            servers
                .iter()
                .filter(|server| server_is_marked_dot_anchor(server))
                .filter_map(|server| server.get("tag").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if anchor_tags.is_empty() {
        return;
    }
    let names_anchor = |tag: &str| anchor_tags.iter().any(|anchor| anchor == tag);
    let final_is_anchor = dns_final_tag(dns).is_some_and(|tag| names_anchor(&tag));
    let resolver_is_anchor = dns
        .get("servers")
        .and_then(Value::as_array)
        .is_some_and(|servers| {
            servers.iter().any(|server| {
                server
                    .get("domain_resolver")
                    .and_then(Value::as_str)
                    .is_some_and(names_anchor)
            })
        });
    let rule_is_anchor = anchor_tags
        .iter()
        .any(|anchor| dns_rules_name_server(dns.get("rules"), anchor));

    let Some(servers) = dns.get_mut("servers").and_then(Value::as_array_mut) else {
        return;
    };
    servers.retain(|server| !server_is_marked_dot_anchor(server));
    let became_empty = servers.is_empty();
    if !became_empty
        && !final_is_anchor
        && !resolver_is_anchor
        && !rule_is_anchor
        && !servers.iter().any(server_needs_bootstrap)
    {
        return;
    }
    if !servers
        .iter()
        .any(|server| dns_server_has_tag(server, "local"))
    {
        servers.insert(0, json!({ "type": "local", "tag": "local" }));
    }
    for server in servers.iter_mut() {
        let names_removed_anchor = server
            .get("domain_resolver")
            .and_then(Value::as_str)
            .is_some_and(names_anchor);
        if names_removed_anchor || server_needs_bootstrap(server) {
            if let Some(obj) = server.as_object_mut() {
                obj.insert("domain_resolver".into(), json!("local"));
            }
        }
    }
    if final_is_anchor || (became_empty && dns_final_tag(dns).is_none()) {
        if let Some(obj) = dns.as_object_mut() {
            obj.insert("final".into(), json!("local"));
        }
    }
    for anchor in &anchor_tags {
        rewire_dns_rule_server(dns.get_mut("rules"), anchor);
    }
}

/// Whether a domain-hosted server has no bootstrap resolver of its own.
fn server_needs_bootstrap(server: &Value) -> bool {
    server.get("domain_resolver").is_none()
        && server
            .get("server")
            .and_then(Value::as_str)
            .is_some_and(|host| host.parse::<std::net::IpAddr>().is_err())
}

/// Whether any rule, including `logical` sub-rules, names `tag` as its server.
fn dns_rules_name_server(rules: Option<&Value>, tag: &str) -> bool {
    let Some(rules) = rules.and_then(Value::as_array) else {
        return false;
    };
    rules.iter().any(|rule| {
        rule.get("server").and_then(Value::as_str) == Some(tag)
            || dns_rules_name_server(rule.get("rules"), tag)
    })
}

/// Merge template + subscription profile into a sing-box config object.
pub fn build_runtime_config(input: &BuildInput) -> Result<RuntimeConfig, ConfigError> {
    build_runtime_config_with_dot(input, TunDnsPlan::Direct(SelectedDot::fallback()))
}

/// [`build_runtime_config`] using the TUN DNS plan chosen before routes exist.
///
/// `Direct` fills the Windows resolver block and rewrites `local` on macOS and
/// Linux. `ViaProxy` answers hijacked queries through the selected proxy.
pub fn build_runtime_config_with_dot(
    input: &BuildInput,
    plan: TunDnsPlan,
) -> Result<RuntimeConfig, ConfigError> {
    validate_template(&input.template)?;
    let capture_intent = input.capture_intent;
    prepare_capture(&input.template, input.platform, capture_intent)?;

    if input.profile.nodes.is_empty() {
        return Err(ConfigError::EmptyOutbounds);
    }

    let mut tag_set: std::collections::HashSet<String> =
        input.profile.all_tags().into_iter().collect();
    let mut outbounds: Vec<Arc<Value>> = Vec::new();

    for node in &input.profile.nodes {
        outbounds.push(prepared_outbound(&node.outbound, &node.tag));
    }

    for group in &input.profile.groups {
        outbounds.push(prepared_outbound(&group.outbound, &group.tag));
    }

    ensure_builtin_outbound(
        &mut outbounds,
        &mut tag_set,
        "direct",
        json!({"type": "direct", "tag": "direct"}),
    );
    ensure_builtin_outbound(
        &mut outbounds,
        &mut tag_set,
        "block",
        json!({"type": "block", "tag": "block"}),
    );

    let fallback = input
        .profile
        .default_outbound
        .clone()
        .filter(|t| tag_set.contains(t))
        .or_else(|| input.profile.groups.first().map(|g| g.tag.clone()))
        .or_else(|| input.profile.nodes.first().map(|n| n.tag.clone()))
        .unwrap_or_else(|| "direct".into());

    let selected = match &input.selected_tag {
        Some(sel) if tag_set.contains(sel) => sel.clone(),
        _ => fallback.clone(),
    };

    // Apply selected default on top-level selector when applicable.
    // A selector default must be one of its members and never itself.
    for ob in &mut outbounds {
        let is_selected_selector = ob.get("tag").and_then(|v| v.as_str())
            == Some(selected.as_str())
            && ob.get("type").and_then(|v| v.as_str()) == Some("selector");
        if !is_selected_selector {
            continue;
        }
        let members: Vec<String> = ob
            .get("outbounds")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if members.iter().any(|m| m == &selected) {
            Arc::make_mut(ob)
                .as_object_mut()
                .unwrap()
                .insert("default".into(), Value::String(selected.clone()));
        }
    }

    // Persisted per-group selections win over subscription defaults (and the
    // selected-tag default above) for selector groups.
    apply_group_selections(&mut outbounds, &input.group_selections);

    // v1 fallback: no groups → inject flat proxy selector
    if input.profile.groups.is_empty() {
        let node_tags: Vec<String> = input.profile.nodes.iter().map(|n| n.tag.clone()).collect();
        let proxy_default = if node_tags.iter().any(|t| t == &selected) {
            selected.clone()
        } else {
            node_tags[0].clone()
        };
        outbounds.push(Arc::new(json!({
            "type": "selector",
            "tag": "proxy",
            "outbounds": node_tags,
            "default": proxy_default,
        })));
        tag_set.insert("proxy".into());
    }

    // Routing mode: the config always carries the full rule set plus two
    // `clash_mode` rules prepended first, so the mode switches live via Clash
    // API `PATCH /configs` and `route.final` keeps the rule-mode value.
    // Global targets the same outbound `ProxyMode::Global` routes to, so
    // homepage node selection keeps working.
    let global_target = if input.profile.groups.is_empty() {
        "proxy".to_string()
    } else {
        fallback.clone()
    };
    let route_final =
        if input.profile.route.final_outbound == "proxy" && input.profile.groups.is_empty() {
            "proxy".to_string()
        } else {
            input.profile.route.final_outbound.clone()
        };

    let mut route = json!({
        "final": route_final,
        "auto_detect_interface": true,
    });

    // Disabled (fingerprint-matched) subscription rules are dropped; custom rules are
    // prepended after the `clash_mode` rules so a custom / subscription rule can never
    // win over the active runtime mode (e.g. a custom `direct` rule in global mode).
    let (final_rules, mut rule_sets): (Vec<Value>, Vec<Value>) = {
        let mut final_rules: Vec<Value> = Vec::new();
        // Reserved bypass rules precede `clash_mode` (`docs/tun.md`): the
        // control path stays direct even in
        // Global mode. Desktop emits them only for a Tun intent; mobile
        // always does.
        prepend_capture_rules(
            &mut final_rules,
            &input.template.tun,
            input.platform,
            capture_intent,
        );
        final_rules.extend(app_proxy_rules(
            &input.template.app_proxies,
            &global_target,
            input.platform,
        ));
        final_rules.push(json!({ "clash_mode": "global", "outbound": global_target }));
        final_rules.push(json!({ "clash_mode": "direct", "outbound": "direct" }));
        let enabled_sub_rules: Vec<Value> = input
            .profile
            .route
            .rules
            .iter()
            .filter(|r| !input.rule_overrides.is_rule_disabled(r))
            // Profiles are filtered at load (`merge.rs`); this covers cached
            // profiles parsed before that filter existed.
            .filter(|r| !rule_never_takes_effect(r))
            .cloned()
            .collect();
        let (mut sub_rules, mut sub_sets) = expand_geoip_rules(
            &enabled_sub_rules,
            &input.profile.route.rule_sets,
            RuleSetSources::of(input),
        );
        ice_config_guard::retain_local_rule_sets(&mut sub_sets);
        let sub_set_tags: std::collections::HashSet<&str> = sub_sets
            .iter()
            .filter_map(|s| s.get("tag").and_then(|v| v.as_str()))
            .collect();
        sub_rules.retain(|rule| rule_set_refs_are_known(rule, &sub_set_tags));
        // Custom rules persist globally and survive subscription switches, but
        // may reference outbounds or rule-sets the new subscription lacks. Skip
        // those instead of failing the build, so a switch can never break
        // Apply / Start; they resume once the references exist again. A
        // leftover "disabled" mark is ignored defensively.
        let (custom_rules, dropped_custom): (Vec<Value>, Vec<String>) = input
            .rule_overrides
            .custom
            .iter()
            .filter(|rule| !input.rule_overrides.is_rule_disabled(rule))
            .fold(
                (Vec::new(), Vec::new()),
                |(mut usable, mut dropped), rule| {
                    if custom_rule_is_usable(rule, &tag_set, &sub_set_tags) {
                        usable.push(rule.clone());
                    } else {
                        dropped.push(serde_json::to_string(rule).unwrap_or_default());
                    }
                    (usable, dropped)
                },
            );
        if !dropped_custom.is_empty() {
            tracing::warn!(
                items = %dropped_custom.join(","),
                "custom rules reference outbounds / rule-sets missing from the active subscription; skipped"
            );
        }
        // Custom rules are expanded the same way: they are persisted verbatim, so a
        // rule written before the add-time validation may still carry `geoip` or
        // `geosite`.
        let (custom_rules, mut all_sets) =
            expand_geoip_rules(&custom_rules, &sub_sets, RuleSetSources::of(input));
        ice_config_guard::retain_local_rule_sets(&mut all_sets);
        final_rules.extend(custom_rules);
        final_rules.extend(sub_rules);
        (final_rules, all_sets)
    };
    if !final_rules.is_empty() {
        route
            .as_object_mut()
            .unwrap()
            .insert("rules".into(), Value::Array(final_rules));
    }
    let mut dns =
        input.profile.dns.clone().unwrap_or_else(|| {
            minimal_dns_block_for_plan(input.platform, input.capture_intent, &plan)
        });

    // Legacy profiles parsed before the `dns.listen` removal may still carry the
    // internal listen key; strip it defensively so cached profiles keep building.
    if let Some(dns_obj) = dns.as_object_mut() {
        dns_obj.remove("__ice_dns_listen");
    }
    ice_config_guard::retain_allowed_dns_servers(&mut dns);
    prune_dangling_dns_refs(&mut dns);
    if !dns_block_is_usable(&dns) {
        dns = minimal_dns_block_for_plan(input.platform, input.capture_intent, &plan);
    }
    match &plan {
        TunDnsPlan::Direct(dot) => {
            if input.platform.is_windows() && !windows_tun_dns(input.platform, input.capture_intent)
            {
                strip_builtin_dot_anchor(&mut dns);
                ensure_local_dns_resolver(&mut dns);
            } else {
                apply_selected_dot_anchor(&mut dns, *dot);
            }
            if (input.platform.is_linux() || input.platform.is_macos())
                && capture_intent == CaptureIntent::Tun
            {
                rewrite_tun_local_dns(&mut dns, *dot);
            }
        }
        TunDnsPlan::ViaProxy { bootstrap } if capture_intent == CaptureIntent::Tun => {
            install_proxy_dns(&mut dns, &global_target, bootstrap);
            prune_dangling_dns_refs(&mut dns);
        }
        TunDnsPlan::ViaProxy { .. } => {}
    }
    // DNS `geosite` matchers resolve to the same bundled files as route rules,
    // adding a set definition when no route rule declared it.
    expand_dns_geosite_rules(&mut dns, &mut rule_sets, RuleSetSources::of(input));
    retain_dns_rules_with_known_sets(&mut dns, &rule_sets);
    // Only inspect source rule-sets that DNS rules actually reference (without
    // `match_response`), avoiding full JSON parsing of unused sets on every build.
    let referenced_dns_rule_sets = collect_dns_rule_set_refs(&dns);
    let legacy_dns_rule_set_tags: HashSet<String> = if referenced_dns_rule_sets.is_empty() {
        HashSet::new()
    } else {
        rule_sets
            .iter()
            .filter_map(|set| {
                let tag = set.get("tag").and_then(Value::as_str)?;
                (referenced_dns_rule_sets.contains(tag) && rule_set_is_known_ip_cidr(set))
                    .then(|| tag.to_string())
            })
            .collect()
    };
    if !rule_sets.is_empty() {
        route
            .as_object_mut()
            .unwrap()
            .insert("rule_set".into(), Value::Array(rule_sets));
    }
    apply_dns_strategy(
        &mut dns,
        &mut route,
        &input.template,
        capture_intent,
        input.platform,
    );
    let legacy_dns_mode =
        reconcile_legacy_dns_rules(&mut dns, |tag| legacy_dns_rule_set_tags.contains(tag))?;
    if input.template.ipv6 && !legacy_dns_mode {
        strip_fakeip_aaaa(&mut dns);
    }

    let default_resolver =
        if !tun_avoids_local_dns(input.platform, capture_intent) && dns_has_local_server(&dns) {
            Some("local".to_string())
        } else {
            select_default_domain_resolver(&dns)
        };
    if let Some(resolver) = default_resolver {
        route
            .as_object_mut()
            .unwrap()
            .insert("default_domain_resolver".into(), json!(resolver));
    }

    validate_route_refs(&route, &tag_set)?;

    let endpoints = split_wireguard_endpoints(&mut outbounds)?;
    let inbounds = capture_inbounds(
        &input.template,
        input.platform,
        capture_intent,
        input.tun_exclude_package.as_deref(),
    )?;
    let mut experimental = json!({
        "clash_api": clash_api_block(&input.template),
    });
    let mut log = generated_log(input.platform);
    apply_shared_root(
        &mut log,
        &mut experimental,
        input.platform,
        input.shared_root.as_deref(),
    );

    let config = RuntimeConfig {
        log,
        dns,
        inbounds,
        outbounds,
        endpoints,
        route,
        experimental,
    };

    finish_runtime(&config, input.platform, capture_intent)?;
    Ok(config)
}

fn emit_tun(platform: HostPlatform, intent: CaptureIntent) -> bool {
    platform.is_mobile() || intent == CaptureIntent::Tun
}

fn prepare_capture(
    template: &LocalTemplate,
    platform: HostPlatform,
    intent: CaptureIntent,
) -> Result<(), ConfigError> {
    if emit_tun(platform, intent) {
        validate_tun_capture(template, platform)?;
    }
    Ok(())
}

/// Gate + TUN parameter validation shared by both builders. Desktop `Tun`
/// configs must not be generated on a platform whose T0 gate is not green,
/// and the emitted inbound needs a valid explicit interface name (locked
/// macOS schema). Mobile omits `interface_name`: libbox hands the TUN options
/// to the platform VPN.
fn validate_tun_capture(
    template: &LocalTemplate,
    platform: HostPlatform,
) -> Result<(), ConfigError> {
    let gate = tun_gate_for(platform);
    if !gate.ready {
        return Err(ConfigError::TunUnavailable(
            gate.reason
                .unwrap_or("TUN unavailable on this platform")
                .to_string(),
        ));
    }
    template
        .tun
        .validate_for(platform)
        .map_err(|e| ConfigError::TunInvalid(e.message))?;
    if !platform.is_mobile() && template.tun.interface_name.is_none() {
        return Err(ConfigError::TunInvalid(
            "tun.interface_name is required to generate a Tun config (platform backend resolves a free name before generation)"
                .into(),
        ));
    }
    Ok(())
}

fn prepend_capture_rules(
    rules: &mut Vec<Value>,
    tun: &TunSettings,
    platform: HostPlatform,
    intent: CaptureIntent,
) {
    if platform.is_mobile() {
        rules.extend(mobile_reserved_rules(tun));
    } else if intent == CaptureIntent::Tun {
        rules.extend(tun_reserved_rules(tun, platform));
    }
}

/// Reserved rules for a mobile VPN.
///
/// Sniff runs first so later domain rules see a domain. Android sets the
/// system resolver to the next IPv4 address on the TUN prefix (`172.19.0.1/30`
/// becomes `172.19.0.2`). That address is private, so it has to be hijacked
/// before the private-network bypass; otherwise those queries are forwarded
/// to a host that does not exist and every lookup fails. Other private,
/// link-local, and multicast destinations stay on the physical network, so a
/// LAN resolver, captive portal, or printer is not captured in global mode.
/// Public DNS is still hijacked. macOS `process_name` rules and the Windows
/// peer-reject / UDP-443 rules are desktop TUN only.
fn mobile_reserved_rules(tun: &TunSettings) -> Vec<Value> {
    let mut rules = vec![json!({ "action": "sniff" })];
    if let Some(dns) = tun_dns_server(&tun.ipv4_address) {
        rules.push(json!({
            "ip_cidr": [dns],
            "protocol": "dns",
            "action": "hijack-dns",
        }));
    }
    rules.push(json!({ "ip_is_private": true, "outbound": "direct" }));
    rules.push(json!({
        "ip_cidr": [
            "127.0.0.0/8", "::1/128", "169.254.0.0/16",
            "224.0.0.0/4", "ff00::/8",
            "fe80::/10", "fc00::/7",
        ],
        "outbound": "direct"
    }));
    rules.push(json!({ "protocol": "dns", "action": "hijack-dns" }));
    rules
}

/// The IPv4 address libbox installs as the VPN DNS server: one past the TUN
/// interface address. A `/32` prefix has no spare address, matching libbox.
fn tun_dns_server(address: &str) -> Option<String> {
    let (addr, prefix_str) = address.split_once('/')?;
    let prefix: u8 = prefix_str.parse().ok()?;
    if prefix >= 32 {
        return None;
    }
    let v4 = addr.parse::<std::net::Ipv4Addr>().ok()?;
    let next = u32::from(v4).checked_add(1)?;
    Some(format!("{}/32", std::net::Ipv4Addr::from(next)))
}

fn mixed_inbound(template: &LocalTemplate) -> Value {
    json!({
        "type": "mixed",
        "tag": "mixed-in",
        "listen": if template.allow_lan {
            "0.0.0.0"
        } else {
            template.mixed_listen.as_str()
        },
        "listen_port": template.mixed_port,
    })
}

fn capture_inbounds(
    template: &LocalTemplate,
    platform: HostPlatform,
    intent: CaptureIntent,
    exclude_package: Option<&str>,
) -> Result<Vec<Value>, ConfigError> {
    let mut inbounds = Vec::new();
    if !platform.is_mobile() {
        inbounds.push(mixed_inbound(template));
    }
    if emit_tun(platform, intent) {
        if platform.is_mobile() {
            inbounds.push(mobile_tun_inbound(
                &template.tun,
                platform,
                exclude_package,
            )?);
        } else {
            inbounds.push(tun_inbound(&template.tun, platform));
        }
    }
    Ok(inbounds)
}

fn apply_shared_root(
    log: &mut Value,
    experimental: &mut Value,
    platform: HostPlatform,
    shared_root: Option<&Path>,
) {
    if !platform.is_mobile() {
        return;
    }
    let Some(root) = shared_root.filter(|path| !path.as_os_str().is_empty()) else {
        return;
    };
    if let Some(obj) = log.as_object_mut() {
        obj.insert("output".into(), json!(root.join("sing-box.log")));
    }
    if let Some(obj) = experimental.as_object_mut() {
        obj.insert(
            "cache_file".into(),
            json!({
                "enabled": true,
                "path": root.join("cache.db"),
            }),
        );
    }
}

fn finish_value(
    config: &Value,
    platform: HostPlatform,
    intent: CaptureIntent,
) -> Result<(), ConfigError> {
    if platform.is_mobile() {
        let inbounds = config
            .get("inbounds")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ConfigError::invalid("/inbounds: missing inbounds array"))?;
        validate_mobile_inbounds(inbounds)?;
        validate_config(config)
    } else {
        validate_config_for_intent(config, intent)
    }
}

fn finish_runtime(
    config: &RuntimeConfig,
    platform: HostPlatform,
    intent: CaptureIntent,
) -> Result<(), ConfigError> {
    if platform.is_mobile() {
        validate_mobile_inbounds(&config.inbounds)?;
        validate_runtime_config(config)
    } else {
        validate_runtime_config_for_intent(config, intent)
    }
}

fn validate_mobile_inbounds(inbounds: &[Value]) -> Result<(), ConfigError> {
    let tun_count = inbounds
        .iter()
        .filter(|inbound| inbound.get("type").and_then(|v| v.as_str()) == Some("tun"))
        .count();
    let mixed_count = inbounds
        .iter()
        .filter(|inbound| inbound.get("type").and_then(|v| v.as_str()) == Some("mixed"))
        .count();
    if tun_count != 1 {
        return Err(ConfigError::invalid(
            "mobile config must contain exactly one tun inbound",
        ));
    }
    if mixed_count != 0 {
        return Err(ConfigError::invalid(
            "mobile config must not contain a mixed inbound",
        ));
    }
    Ok(())
}

/// Address used when a stored WireGuard node has no `local_address`.
/// sing-box 1.13 requires the endpoint `address` field.
const WIREGUARD_DEFAULT_ADDRESS: &str = "10.0.0.2/32";

pub(crate) fn split_wireguard_endpoints(
    outbounds: &mut Vec<Arc<Value>>,
) -> Result<Vec<Value>, ConfigError> {
    let mut kept = Vec::with_capacity(outbounds.len());
    let mut endpoints = Vec::new();
    for outbound in outbounds.iter() {
        if outbound.get("type").and_then(|v| v.as_str()) == Some("wireguard") {
            endpoints.push(wireguard_endpoint(outbound.as_ref())?);
        } else {
            kept.push(Arc::clone(outbound));
        }
    }
    *outbounds = kept;
    Ok(endpoints)
}

/// Rewrite the subscription parser's pre-1.13 WireGuard outbound into a
/// sing-box 1.13 endpoint. Selector member tags are left in place: the core
/// registers endpoints as outbounds.
pub(crate) fn wireguard_endpoint(outbound: &Value) -> Result<Value, ConfigError> {
    let tag = outbound
        .get("tag")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if tag.is_empty() {
        return Err(ConfigError::invalid("wireguard endpoint is missing a tag"));
    }
    let private_key = outbound
        .get("private_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if private_key.is_empty() {
        return Err(ConfigError::invalid(format!(
            "wireguard endpoint {tag} is missing private_key"
        )));
    }
    if outbound
        .get("peers")
        .and_then(|v| v.as_array())
        .is_some_and(|peers| !peers.is_empty())
    {
        let mut endpoint = outbound.clone();
        if let Some(obj) = endpoint.as_object_mut() {
            for key in [
                "server",
                "server_port",
                "peer_public_key",
                "local_address",
                "preshared_key",
            ] {
                obj.remove(key);
            }
            obj.insert("type".into(), json!("wireguard"));
            if !obj.contains_key("address") {
                obj.insert("address".into(), wireguard_address(outbound));
            }
        }
        return Ok(endpoint);
    }

    let server = outbound
        .get("server")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let port = outbound
        .get("server_port")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if server.is_empty() || !(1..=65535).contains(&port) {
        return Err(ConfigError::invalid(format!(
            "wireguard endpoint {tag} is missing a peer server"
        )));
    }
    let public_key = outbound
        .get("peer_public_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if public_key.is_empty() {
        return Err(ConfigError::invalid(format!(
            "wireguard endpoint {tag} is missing peer_public_key"
        )));
    }
    let mut peer = json!({
        "address": server,
        "port": port,
        "public_key": public_key,
        "allowed_ips": ["0.0.0.0/0", "::/0"],
    });
    if let Some(preshared) = outbound
        .get("preshared_key")
        .and_then(|v| v.as_str())
        .filter(|value| !value.is_empty())
    {
        peer["pre_shared_key"] = json!(preshared);
    }
    if let Some(reserved) = outbound.get("reserved") {
        peer["reserved"] = reserved.clone();
    }
    let mut endpoint = json!({
        "type": "wireguard",
        "tag": tag,
        "private_key": private_key,
        "address": wireguard_address(outbound),
        "peers": [peer],
    });
    if let Some(mtu) = outbound.get("mtu") {
        endpoint["mtu"] = mtu.clone();
    }
    Ok(endpoint)
}

fn wireguard_address(outbound: &Value) -> Value {
    match outbound.get("local_address") {
        Some(Value::Array(items)) if !items.is_empty() => Value::Array(items.clone()),
        Some(Value::String(addr)) if !addr.is_empty() => json!([addr]),
        _ => json!([WIREGUARD_DEFAULT_ADDRESS]),
    }
}

/// Same physical-network exclusions as the desktop TUN inbound. libbox turns
/// this into Android `VpnService.Builder.excludeRoute`, so those prefixes
/// never enter the tunnel.
const TUN_ROUTE_EXCLUDE_ADDRESS: &[&str] = &[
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
];

fn mobile_tun_inbound(
    tun: &TunSettings,
    platform: HostPlatform,
    exclude_package: Option<&str>,
) -> Result<Value, ConfigError> {
    let package = android_exclude_package(platform, exclude_package)?;
    let mut inbound = json!({
        "type": "tun",
        "tag": "tun-in",
        "address": [tun.ipv4_address, tun.ipv6_address],
        "mtu": tun.mtu,
        "auto_route": tun.auto_route,
        "strict_route": tun.strict_route,
        "stack": tun.stack,
        "route_exclude_address": TUN_ROUTE_EXCLUDE_ADDRESS,
    });
    if let Some(package) = package {
        inbound["exclude_package"] = json!([package]);
    }
    Ok(inbound)
}

fn android_exclude_package(
    platform: HostPlatform,
    package: Option<&str>,
) -> Result<Option<&str>, ConfigError> {
    if platform != HostPlatform::Android {
        return Ok(None);
    }
    let Some(package) = package.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if !is_android_package_name(package) {
        return Err(ConfigError::invalid(format!(
            "tun_exclude_package is not an Android package name: {package}"
        )));
    }
    Ok(Some(package))
}

/// DNS hijack rule for a `Tun` config: port-53 traffic is diverted into the
/// sing-box DNS engine so answers come from the subscription's resolvers
/// (DoH / DoT / fake-ip) instead of the system resolver.
///
/// This replaces the TUN inbound `dns_hijack` field, which the pinned
/// core rejects as an unknown field (the feature moved to route
/// rule actions in sing-box 1.9).
pub fn tun_dns_hijack_rule() -> Value {
    json!({ "port": [53], "action": "hijack-dns" })
}

/// Windows TUN hijack: IPv4 destination port 53 only.
///
/// IPv6 capture is unusable on this pin (#4178); hijacking IPv6 `:53` feeds
/// broken packets into the DNS engine (`bad rdata` / `buffer size too small`).
/// Those packets hit the peer-reject rule instead.
fn windows_tun_dns_hijack_rule() -> Value {
    json!({ "ip_version": 4, "port": [53], "action": "hijack-dns" })
}

/// Reserved bypass route rules for a `Tun` config (locked in `docs/tun.md`).
/// Order is fixed: the control path and local traffic are never captured or
/// sniffed. macOS/generic puts `hijack-dns` after `process_name` so the core's
/// own DNS dials stay direct; Windows puts the IPv4 port-53 hijack first, then
/// the process bypass, peer/QUIC rejection, local/private bypass, and sniff.
/// The reason each ordering is required (and the UDP/QUIC trade-off) is in
/// `docs/tun.md`.
pub fn tun_reserved_rules(tun: &TunSettings, platform: HostPlatform) -> Vec<Value> {
    tun_reserved_rules_for(tun, platform.is_windows())
}

/// Platform-selectable reserved-rule builder so the Windows shape is testable
/// on any host.
fn tun_reserved_rules_for(tun: &TunSettings, windows: bool) -> Vec<Value> {
    if windows {
        let mut rules = vec![windows_tun_dns_hijack_rule()];
        // Scoped to `tun-in` so the app's own `mixed-in` probes (e.g. exit IP
        // probe) still traverse proxy rules while direct TUN dials bypass loops.
        rules.push(json!({
            "inbound": ["tun-in"],
            "process_name": [
                "ice-box",
                "sing-box",
                "ice-box-cli",
                "ice-box.exe",
                "sing-box.exe",
                "ice-box-cli.exe"
            ],
            "outbound": "direct",
        }));
        let mut tun_cidrs = Vec::new();
        if let Some(cidr) = tun_network_cidr(&tun.ipv4_address) {
            tun_cidrs.push(json!(cidr));
        }
        if let Some(cidr) = tun_network_cidr(&tun.ipv6_address) {
            tun_cidrs.push(json!(cidr));
        }
        rules.push(json!({
            "ip_cidr": tun_cidrs,
            "action": "reject",
            "method": "drop",
        }));
        rules.push(json!({
            "network": "udp",
            "port": [443],
            "action": "reject",
        }));
        rules.push(json!({ "ip_is_private": true, "outbound": "direct" }));
        rules.push(json!({
            "ip_cidr": [
                "127.0.0.0/8", "::1/128", "169.254.0.0/16",
                "224.0.0.0/4", "ff00::/8"
            ],
            "outbound": "direct"
        }));
        rules.push(json!({ "action": "sniff" }));
        return rules;
    }

    let mut rules = vec![json!({
        "inbound": ["tun-in"],
        "process_name": ["ice-box", "sing-box", "ice-box-cli"],
        "outbound": "direct"
    })];
    if tun.dns_hijack {
        rules.push(tun_dns_hijack_rule());
    }
    rules.push(json!({ "ip_is_private": true, "outbound": "direct" }));
    rules.push(json!({
        "ip_cidr": [
            "127.0.0.0/8", "::1/128", "169.254.0.0/16",
            "224.0.0.0/4", "ff00::/8"
        ],
        "outbound": "direct"
    }));
    rules.push(json!({ "action": "sniff" }));
    rules
}

/// The network CIDR of a `host/prefix` address (host bits zeroed): the TUN
/// sub-range that must never be dialed back into the core.
fn tun_network_cidr(address: &str) -> Option<String> {
    let (addr, prefix_str) = address.split_once('/')?;
    let prefix: u8 = prefix_str.parse().ok()?;
    if let Ok(v4) = addr.parse::<std::net::Ipv4Addr>() {
        if prefix > 32 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Some(format!(
            "{}/{}",
            std::net::Ipv4Addr::from(u32::from(v4) & mask),
            prefix
        ))
    } else if let Ok(v6) = addr.parse::<std::net::Ipv6Addr>() {
        if prefix > 128 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u128::MAX << (128 - prefix)
        };
        Some(format!(
            "{}/{}",
            std::net::Ipv6Addr::from(u128::from(v6) & mask),
            prefix
        ))
    } else {
        None
    }
}

/// The locked TUN inbound shape for the bundled sing-box (`docs/tun.md`):
/// dual-stack `address` list, sub-range auto_route, and the fixed
/// `route_exclude_address` / `loopback_address` sets.
///
/// `dns_mode` is pinned because the pinned core defaults to `hijack` when
/// `auto_route` is on. On Windows that installs WFP filters blocking port 53
/// outside the TUN, which breaks LAN DNS for excluded routes, so it stays
/// `native`. Elsewhere the backend owns system DNS, so `disabled` leaves DNS to
/// the explicit `hijack-dns` route rules.
fn tun_inbound(tun: &TunSettings, platform: HostPlatform) -> Value {
    let dns_mode = if platform.is_windows() {
        "native"
    } else {
        "disabled"
    };
    let mut inbound = json!({
        "type": "tun",
        "tag": "tun-in",
        "interface_name": tun.interface_name,
        "address": [tun.ipv4_address, tun.ipv6_address],
        "mtu": tun.mtu,
        "dns_mode": dns_mode,
        "auto_route": tun.auto_route,
        "strict_route": tun.strict_route,
        "stack": tun.stack,
        "route_exclude_address": TUN_ROUTE_EXCLUDE_ADDRESS,
        "loopback_address": ["127.0.0.1", "::1"],
    });
    // `interface_name` is Some here by construction; keep the key absent if a
    // future caller relaxes the requirement.
    if tun.interface_name.is_none() {
        inbound
            .as_object_mut()
            .expect("tun inbound is an object")
            .remove("interface_name");
    }
    inbound
}

/// Whether a subscription rule can never take effect, so it is neither emitted
/// nor listed on the Rules page.
///
/// `sniff` and `hijack-dns` actions: the builder emits its own in the place
/// each capture shape needs ([`tun_reserved_rules`]). A top-level `clash_mode`
/// rule for any mode but `rule`: the app's own Global and Direct rules come
/// first, so it is shadowed or names a mode that is never set.
pub fn rule_never_takes_effect(rule: &Value) -> bool {
    if matches!(
        rule.get("action").and_then(Value::as_str),
        Some("sniff" | "hijack-dns")
    ) {
        return true;
    }
    match rule.get("clash_mode") {
        Some(Value::String(mode)) => !mode.eq_ignore_ascii_case("rule"),
        _ => false,
    }
}

/// Cached listing of the bundled rule-set directory: dir, mtime, entry count, names.
type GeoipCodeCache = Option<(PathBuf, Option<SystemTime>, usize, HashSet<String>)>;

/// Whether a local rule-set is known to contain only `ip_cidr` entries.
///
/// A source-format set is inspected on disk: pure-IP when it has at least one
/// `ip_cidr` and no other match field, mirroring the core's
/// `ContainsIPCIDRRule && !ContainsNonIPCIDRRule` metadata. A `geoip-*` name is
/// only a fallback for binary and unreadable sets. Domain-only GeoSite sets must
/// not force legacy DNS mode, so the name alone never decides.
///
/// An arbitrarily named binary set counts as not-known-IP; using one as an IP
/// filter needs `match_response` to stay loadable.
fn rule_set_is_known_ip_cidr(set: &Value) -> bool {
    if set.get("type").and_then(Value::as_str) != Some("local") {
        return false;
    }
    let tag = set.get("tag").and_then(Value::as_str).unwrap_or_default();
    let path = set.get("path").and_then(Value::as_str);
    let file_name = path
        .and_then(|path| Path::new(path).file_name())
        .and_then(|name| name.to_str());
    let name_is_geoip =
        tag.starts_with("geoip-") || file_name.is_some_and(|name| name.starts_with("geoip-"));
    if rule_set_format(set, file_name) == Some("source") {
        if let Some(pure_ip) = path.and_then(|path| source_rule_set_is_pure_ip(Path::new(path))) {
            return pure_ip;
        }
    }
    name_is_geoip
}

/// The explicit `format` field, or the extension-derived default.
fn rule_set_format(set: &Value, file_name: Option<&str>) -> Option<&'static str> {
    match set.get("format").and_then(Value::as_str) {
        Some("source") => Some("source"),
        Some("binary") => Some("binary"),
        Some(_) => None,
        None => file_name.and_then(|name| {
            if name.ends_with(".json") {
                Some("source")
            } else if name.ends_with(".srs") {
                Some("binary")
            } else {
                None
            }
        }),
    }
}

fn collect_dns_rule_set_refs(dns: &Value) -> HashSet<String> {
    fn walk(rules: Option<&Value>, out: &mut HashSet<String>) {
        let Some(rules) = rules.and_then(Value::as_array) else {
            return;
        };
        for rule in rules {
            let Some(obj) = rule.as_object() else {
                continue;
            };
            if obj.get("match_response").and_then(Value::as_bool) != Some(true) {
                match obj.get("rule_set") {
                    Some(Value::String(tag)) => {
                        out.insert(tag.clone());
                    }
                    Some(Value::Array(tags)) => {
                        for tag in tags.iter().filter_map(Value::as_str) {
                            out.insert(tag.to_string());
                        }
                    }
                    _ => {}
                }
            }
            walk(obj.get("rules"), out);
        }
    }
    let mut out = HashSet::new();
    walk(dns.get("rules"), &mut out);
    out
}

/// Inspect a source-format local rule-set for `ip_cidr`-only contents.
///
/// Returns `None` when the file cannot be read or parsed, so the caller can
/// fall back to the name heuristic.
fn source_rule_set_is_pure_ip(path: &Path) -> Option<bool> {
    let raw = ice_config_guard::read_rule_set_file(path).ok()?;
    let doc: Value = serde_json::from_slice(&raw).ok()?;
    let rules = doc.get("rules").and_then(Value::as_array)?;
    let mut contents = SourceRuleSetContents::default();
    for rule in rules {
        inspect_source_headless_rule(rule, &mut contents);
    }
    Some(contents.has_ip_cidr && !contents.has_non_ip)
}

#[derive(Default)]
struct SourceRuleSetContents {
    has_ip_cidr: bool,
    has_non_ip: bool,
}

/// Walk one source-format headless rule. Logical wrappers recurse; any field
/// other than `ip_cidr` / `invert` on an ordinary rule marks the set as
/// non-IP, matching the core's `isNonIPCIDRHeadlessRule`.
fn inspect_source_headless_rule(rule: &Value, contents: &mut SourceRuleSetContents) {
    let Some(obj) = rule.as_object() else {
        contents.has_non_ip = true;
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("logical") {
        let Some(children) = obj.get("rules").and_then(Value::as_array) else {
            contents.has_non_ip = true;
            return;
        };
        for child in children {
            inspect_source_headless_rule(child, contents);
        }
        return;
    }
    for (key, value) in obj {
        match key.as_str() {
            // Neither is a match field for the core's IP-only metadata.
            "type" | "invert" => {}
            "ip_cidr" => {
                if !json_listable_is_empty(value) {
                    contents.has_ip_cidr = true;
                }
            }
            _ => contents.has_non_ip = true,
        }
    }
}

fn json_listable_is_empty(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty(),
        Value::String(text) => text.trim().is_empty(),
        Value::Null => true,
        _ => false,
    }
}

fn geoip_code_cache() -> &'static Mutex<GeoipCodeCache> {
    static CACHE: Mutex<GeoipCodeCache> = Mutex::new(None);
    &CACHE
}

/// File stems (`geoip-us`, `geosite-netflix`) of the bundled `.srs` rule-sets
/// in `dir`. Only these names can become rule-set paths, so a rule value can
/// never point outside the bundled directory.
pub(crate) fn bundled_rule_set_names(dir: &Path) -> HashSet<String> {
    let mtime = fs::metadata(dir).and_then(|m| m.modified()).ok();
    let count = fs::read_dir(dir)
        .map(|entries| entries.count())
        .unwrap_or(0);
    let mut cache = geoip_code_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_dir, cached_mtime, cached_count, names)) = cache.as_ref() {
        if cached_dir == dir && *cached_mtime == mtime && *cached_count == count {
            return names.clone();
        }
    }
    let mut names = HashSet::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(stem) = name.strip_suffix(".srs") {
                if stem.starts_with("geoip-") || stem.starts_with("geosite-") {
                    names.insert(stem.to_string());
                }
            }
        }
    }
    *cache = Some((dir.to_path_buf(), mtime, count, names.clone()));
    names
}

/// Drop the on-disk rule-set listing cache after that directory changes.
pub fn invalidate_geoip_code_cache() {
    geoip_code_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
}

/// Whether the bundled rule-set `name` (`geosite-us`) is on disk in `dir`.
/// Uses the same listing as the config builder.
pub fn bundled_rule_set_is_present(dir: &Path, name: &str) -> bool {
    bundled_rule_set_names(dir).contains(name)
}

/// Where rule-set files come from: the bundled `.srs` directory (app
/// resources) and the cache of sanitized downloads (data dir).
#[derive(Clone, Copy)]
struct RuleSetSources<'a> {
    bundled_dir: Option<&'a Path>,
    cache_dir: Option<&'a Path>,
}

impl<'a> RuleSetSources<'a> {
    fn of(input: &'a BuildInput) -> Self {
        Self {
            bundled_dir: input.geoip_rule_set_dir.as_deref(),
            cache_dir: input.rule_set_cache_dir.as_deref(),
        }
    }

    fn bundled_names(&self) -> Option<HashSet<String>> {
        self.bundled_dir.map(bundled_rule_set_names)
    }

    /// The cached canonical JSON for `url`, when it has been downloaded.
    fn cached(&self, url: &str) -> Option<PathBuf> {
        let path = crate::rule_set_cache_path(self.cache_dir?, url);
        path.is_file().then_some(path)
    }

    /// Local set for a legacy geo name (`geosite-us`): the bundled file, or
    /// the downloaded copy of its upstream when it is not bundled.
    fn geo_set(&self, present: Option<&HashSet<String>>, name: &str) -> Option<Value> {
        if let (Some(dir), Some(names)) = (self.bundled_dir, present) {
            if names.contains(name) {
                return Some(bundled_local_set(dir, name, name));
            }
        }
        let url = crate::upstream_url_for_name(name)?;
        self.cached(&url).map(|path| cached_local_set(&path, name))
    }

    /// Local set for a `download` marker: the downloaded copy, else its
    /// bundled fallback.
    fn download_set(
        &self,
        present: Option<&HashSet<String>>,
        set: &Value,
        tag: &str,
    ) -> Option<Value> {
        if let Some(path) = crate::download_rule_set_url(set).and_then(|url| self.cached(url)) {
            return Some(cached_local_set(&path, tag));
        }
        let name = crate::download_rule_set_fallback(set)?;
        let dir = self.bundled_dir?;
        present?
            .contains(name)
            .then(|| bundled_local_set(dir, tag, name))
    }
}

fn bundled_local_set(dir: &Path, tag: &str, name: &str) -> Value {
    json!({
        "type": "local",
        "tag": tag,
        "format": "binary",
        "path": dir.join(format!("{name}.srs")),
    })
}

fn cached_local_set(path: &Path, tag: &str) -> Value {
    json!({
        "type": "local",
        "tag": tag,
        "format": "source",
        "path": path,
    })
}

/// Resolve `bundled` profile rule-sets to the bundled directory, and expand
/// legacy `geoip` / `geosite` matchers into local rule-set references
/// to the bundled `geoip-{code}.srs` / `geosite-{category}.srs` files (sing-box
/// 1.13 removed both rule options). A rule is dropped (counted via tracing
/// warn) instead of failing the build when a file it needs is missing, or when
/// it combines `geoip` with `geosite` or with `rule_set`: one `rule_set` list
/// would turn their AND into an OR.
fn expand_geoip_rules(
    rules: &[Value],
    rule_sets: &[Value],
    sources: RuleSetSources<'_>,
) -> (Vec<Value>, Vec<Value>) {
    let mut kept = Vec::with_capacity(rules.len());
    let mut dropped: Vec<String> = Vec::new();
    let present = sources.bundled_names();
    // `bundled` profile sets name a bundled file and `download` sets a
    // downloaded one; point them at this app's copy, or drop them (and,
    // later, the rules that reference them) when no file is there.
    let mut sets = Vec::with_capacity(rule_sets.len());
    for set in rule_sets {
        let kind = set.get("type").and_then(Value::as_str);
        let tag = set.get("tag").and_then(Value::as_str);
        if kind == Some(crate::DOWNLOAD_RULE_SET_TYPE) {
            match tag.and_then(|tag| sources.download_set(present.as_ref(), set, tag)) {
                Some(local) => sets.push(local),
                None => dropped.push(
                    tag.map_or_else(|| "download".to_string(), |tag| format!("download:{tag}")),
                ),
            }
            continue;
        }
        if kind != Some(crate::BUNDLED_RULE_SET_TYPE) {
            sets.push(set.clone());
            continue;
        }
        let name = crate::bundled_rule_set_name(set);
        match (name, tag, sources.bundled_dir) {
            (Some(name), Some(tag), Some(dir))
                if present.as_ref().is_some_and(|names| names.contains(name)) =>
            {
                sets.push(bundled_local_set(dir, tag, name));
            }
            _ => dropped.push(name.unwrap_or("bundled").to_string()),
        }
    }

    for rule in rules {
        let mut rule = rule.clone();
        match expand_geo_rule(
            &mut rule,
            crate::remote_rule_set::ROUTE_GEO_KINDS,
            sources,
            present.as_ref(),
            &mut sets,
        ) {
            Ok(()) => kept.push(rule),
            Err(reason) => dropped.push(reason),
        }
    }

    if !dropped.is_empty() {
        dropped.sort();
        dropped.dedup();
        tracing::warn!(
            items = %dropped.join(","),
            "rule-set files missing (not bundled and not downloaded yet); rule-sets and rules dropped"
        );
    }
    (kept, sets)
}

/// Expand legacy `geosite` matchers in top-level DNS rules into references to
/// the bundled `geosite-{category}.srs` files, adding each set to `rule_sets`
/// when no route rule declared it. A rule is dropped when a file it needs is
/// missing, when it also has `geoip`, or when it already lists `rule_set`
/// (merging the lists would turn their AND into an OR).
///
/// `geoip` DNS rules are dropped, not expanded: they match the response
/// address, which a `rule_set` reference only does under `match_response`,
/// and the pinned core refuses to start on the legacy field (GeoIP was
/// removed in sing-box 1.12).
fn expand_dns_geosite_rules(
    dns: &mut Value,
    rule_sets: &mut Vec<Value>,
    sources: RuleSetSources<'_>,
) {
    let Some(rules) = dns.get_mut("rules").and_then(Value::as_array_mut) else {
        return;
    };
    if !rules
        .iter()
        .any(|rule| rule.get("geosite").is_some() || rule.get("geoip").is_some())
    {
        return;
    }
    let present = sources.bundled_names();
    let mut dropped: Vec<String> = Vec::new();
    rules.retain_mut(|rule| {
        if rule.get("geoip").is_some() {
            dropped.push("geoip".into());
            return false;
        }
        match expand_geo_rule(
            rule,
            crate::remote_rule_set::DNS_GEO_KINDS,
            sources,
            present.as_ref(),
            rule_sets,
        ) {
            Ok(()) => true,
            Err(reason) => {
                dropped.push(reason);
                false
            }
        }
    });
    if !dropped.is_empty() {
        dropped.sort();
        dropped.dedup();
        tracing::warn!(
            items = %dropped.join(","),
            "DNS rules with legacy geo matchers dropped: geoip is unsupported by the core, or GeoSite rule-set files are missing (not bundled and not downloaded yet)"
        );
    }
}

/// Rewrite one rule's legacy geo matcher (see
/// [`crate::remote_rule_set::geo_matcher`]) into a `rule_set` reference,
/// adding each resolved set to `sets` once. `Err` names why the rule must be
/// dropped: the unresolved set, or the invalid combination.
fn expand_geo_rule(
    rule: &mut Value,
    kinds: &[&str],
    sources: RuleSetSources<'_>,
    present: Option<&HashSet<String>>,
    sets: &mut Vec<Value>,
) -> Result<(), String> {
    use crate::remote_rule_set::{geo_matcher, GeoMatcher};
    let (kind, tags) = match geo_matcher(rule, kinds) {
        GeoMatcher::None => return Ok(()),
        GeoMatcher::Invalid(reason) => return Err(reason.to_string()),
        GeoMatcher::Expand { kind, codes } => (
            kind,
            codes
                .into_iter()
                .map(|code| format!("{kind}-{code}"))
                .collect::<Vec<String>>(),
        ),
    };
    let mut resolved = Vec::with_capacity(tags.len());
    for tag in &tags {
        match sources.geo_set(present, tag) {
            Some(local) => resolved.push(local),
            None => return Err(tag.clone()),
        }
    }
    for (tag, local) in tags.iter().zip(resolved) {
        if !sets
            .iter()
            .any(|set| set.get("tag").and_then(Value::as_str) == Some(tag.as_str()))
        {
            sets.push(local);
        }
    }
    let obj = rule.as_object_mut().expect("geo rule is object");
    obj.remove(kind);
    obj.insert(
        "rule_set".into(),
        Value::Array(tags.into_iter().map(Value::String).collect()),
    );
    Ok(())
}

/// Drop DNS rules that reference a rule-set missing from the final
/// `route.rule_set` (a `download` set not fetched yet, a missing bundled
/// file). sing-box refuses to start on an unknown rule-set tag, and route
/// rules are already filtered the same way.
fn retain_dns_rules_with_known_sets(dns: &mut Value, rule_sets: &[Value]) {
    let Some(rules) = dns.get_mut("rules").and_then(Value::as_array_mut) else {
        return;
    };
    let tags: HashSet<&str> = rule_sets
        .iter()
        .filter_map(|set| set.get("tag").and_then(Value::as_str))
        .collect();
    let before = rules.len();
    rules.retain(|rule| rule_set_refs_are_known(rule, &tags));
    if rules.len() != before {
        tracing::warn!(
            dropped = before - rules.len(),
            "DNS rules reference rule-sets that are not available yet; rules dropped"
        );
    }
}

pub(crate) fn ensure_builtin_outbound(
    outbounds: &mut Vec<Arc<Value>>,
    tags: &mut std::collections::HashSet<String>,
    tag: &str,
    value: Value,
) {
    if !tags.contains(tag) {
        tags.insert(tag.to_string());
        outbounds.push(Arc::new(value));
    }
}

pub(crate) fn validate_route_refs(
    route: &Value,
    tags: &std::collections::HashSet<String>,
) -> Result<(), ConfigError> {
    if let Some(final_tag) = route.get("final").and_then(|v| v.as_str()) {
        if final_tag != "direct" && final_tag != "block" && !tags.contains(final_tag) {
            return Err(ConfigError::RouteInvalid(format!(
                "route.final references unknown outbound: {final_tag}"
            )));
        }
    }
    let set_tags: std::collections::HashSet<&str> = route
        .get("rule_set")
        .and_then(|v| v.as_array())
        .map(|sets| {
            sets.iter()
                .filter_map(|entry| entry.get("tag").and_then(|v| v.as_str()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(rules) = route.get("rules").and_then(|v| v.as_array()) {
        for rule in rules {
            validate_one_route_rule(rule, tags, &set_tags)?;
        }
    }
    Ok(())
}

fn validate_one_route_rule(
    rule: &Value,
    tags: &std::collections::HashSet<String>,
    set_tags: &std::collections::HashSet<&str>,
) -> Result<(), ConfigError> {
    if let Some(outbound) = rule.get("outbound").and_then(|v| v.as_str()) {
        if outbound != "direct" && outbound != "block" && !tags.contains(outbound) {
            return Err(ConfigError::RouteInvalid(format!(
                "route rule references unknown outbound: {outbound}"
            )));
        }
    }
    if !rule_set_field_known(rule, set_tags) {
        return Err(ConfigError::RouteInvalid(format!(
            "route rule references unknown rule_set: {}",
            rule.get("rule_set")
                .map(|value| value.to_string())
                .unwrap_or_default()
        )));
    }
    if rule.get("type").and_then(|v| v.as_str()) == Some("logical") {
        let Some(nested) = rule.get("rules").and_then(|v| v.as_array()) else {
            return Err(ConfigError::RouteInvalid(
                "logical route rule is missing rules".into(),
            ));
        };
        for child in nested {
            validate_one_route_rule(child, tags, set_tags)?;
        }
    }
    Ok(())
}

/// True when a custom rule only references outbounds / rule-sets that exist in
/// the current build; unknown references would otherwise fail route validation
/// and block Apply / Start after a subscription switch.
fn custom_rule_is_usable(
    rule: &Value,
    outbound_tags: &std::collections::HashSet<String>,
    rule_set_tags: &std::collections::HashSet<&str>,
) -> bool {
    if let Some(out) = rule.get("outbound").and_then(|v| v.as_str()) {
        if !outbound_tags.contains(out) {
            return false;
        }
    }
    rule_set_refs_are_known(rule, rule_set_tags)
}

pub(crate) fn rule_set_refs_are_known(
    rule: &Value,
    rule_set_tags: &std::collections::HashSet<&str>,
) -> bool {
    if !rule_set_field_known(rule, rule_set_tags) {
        return false;
    }
    if rule.get("type").and_then(|v| v.as_str()) == Some("logical") {
        return rule
            .get("rules")
            .and_then(|v| v.as_array())
            .is_some_and(|rules| {
                !rules.is_empty()
                    && rules
                        .iter()
                        .all(|child| rule_set_refs_are_known(child, rule_set_tags))
            });
    }
    true
}

/// `rule_set` is either one tag or a list of tags. Any other value is not a
/// reference, so the rule must not survive after its set is removed.
fn rule_set_field_known(rule: &Value, rule_set_tags: &std::collections::HashSet<&str>) -> bool {
    match rule.get("rule_set") {
        None => true,
        Some(Value::String(tag)) => rule_set_tags.contains(tag.as_str()),
        Some(Value::Array(items)) => items
            .iter()
            .all(|item| item.as_str().is_some_and(|tag| rule_set_tags.contains(tag))),
        Some(_) => false,
    }
}

pub fn validate_config(config: &Value) -> Result<(), ConfigError> {
    let obj = config
        .as_object()
        .ok_or_else(|| ConfigError::invalid("/: root must be an object"))?;
    let inbounds = obj
        .get("inbounds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ConfigError::invalid("/inbounds: missing or not an array"))?;
    let outbounds = obj
        .get("outbounds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ConfigError::invalid("/outbounds: missing or not an array"))?;
    let endpoints = match config.get("endpoints") {
        None => &[][..],
        Some(value) => value
            .as_array()
            .ok_or_else(|| ConfigError::invalid("/endpoints: must be an array"))?,
    };
    validate_config_parts(
        inbounds,
        outbounds.iter(),
        endpoints,
        config.pointer("/route/final").and_then(|v| v.as_str()),
        config.pointer("/route/rules").and_then(|v| v.as_array()),
        config
            .pointer("/experimental/clash_api/external_controller")
            .and_then(|v| v.as_str()),
    )
}

pub fn validate_runtime_config(config: &RuntimeConfig) -> Result<(), ConfigError> {
    validate_config_parts(
        &config.inbounds,
        config.outbounds.iter().map(|o| o.as_ref()),
        &config.endpoints,
        config.route.get("final").and_then(|v| v.as_str()),
        config.route.get("rules").and_then(|v| v.as_array()),
        config
            .experimental
            .pointer("/clash_api/external_controller")
            .and_then(|v| v.as_str()),
    )
}

fn validate_config_parts<'a, I>(
    inbounds: &[Value],
    outbounds: I,
    endpoints: &[Value],
    route_final: Option<&str>,
    route_rules: Option<&Vec<Value>>,
    clash_controller: Option<&str>,
) -> Result<(), ConfigError>
where
    I: IntoIterator<Item = &'a Value>,
{
    if inbounds.is_empty() {
        return Err(ConfigError::invalid("/inbounds: must be non-empty"));
    }
    let mut inbound_tags = std::collections::HashSet::new();
    for (idx, inbound) in inbounds.iter().enumerate() {
        let tag = inbound
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if tag.is_empty() {
            return Err(ConfigError::invalid(format!(
                "/inbounds/{idx}/tag: missing"
            )));
        }
        if !inbound_tags.insert(tag.to_string()) {
            return Err(ConfigError::invalid(format!(
                "/inbounds/{idx}/tag: duplicate tag {tag}"
            )));
        }
    }

    let outbounds: Vec<&Value> = outbounds.into_iter().collect();
    if outbounds.is_empty() {
        return Err(ConfigError::invalid("/outbounds: must be non-empty"));
    }
    let mut outbound_tags = std::collections::HashSet::new();
    for (idx, outbound) in outbounds.iter().enumerate() {
        let tag = outbound
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if tag.is_empty() {
            return Err(ConfigError::invalid(format!(
                "/outbounds/{idx}/tag: missing"
            )));
        }
        if !outbound_tags.insert(tag.to_string()) {
            return Err(ConfigError::invalid(format!(
                "/outbounds/{idx}/tag: duplicate tag {tag}"
            )));
        }
    }
    for (idx, endpoint) in endpoints.iter().enumerate() {
        let tag = endpoint
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if tag.is_empty() {
            return Err(ConfigError::invalid(format!(
                "/endpoints/{idx}/tag: missing"
            )));
        }
        if !outbound_tags.insert(tag.to_string()) {
            return Err(ConfigError::invalid(format!(
                "/endpoints/{idx}/tag: duplicate tag {tag}"
            )));
        }
    }

    if let Some(final_tag) = route_final {
        if !outbound_tags.contains(final_tag) {
            return Err(ConfigError::invalid(format!(
                "/route/final: unknown outbound {final_tag}"
            )));
        }
    }
    if let Some(rules) = route_rules {
        for (idx, rule) in rules.iter().enumerate() {
            if let Some(out) = rule.get("outbound").and_then(|v| v.as_str()) {
                if !outbound_tags.contains(out) {
                    return Err(ConfigError::invalid(format!(
                        "/route/rules/{idx}/outbound: unknown outbound {out}"
                    )));
                }
            }
        }
    }

    for (idx, outbound) in outbounds.iter().enumerate() {
        let ty = outbound.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(ty, "selector" | "urltest") {
            continue;
        }
        let Some(members) = outbound.get("outbounds").and_then(|v| v.as_array()) else {
            continue;
        };
        for (j, member) in members.iter().enumerate() {
            let Some(tag) = member.as_str() else {
                continue;
            };
            if !outbound_tags.contains(tag) {
                return Err(ConfigError::invalid(format!(
                    "/outbounds/{idx}/outbounds/{j}: unknown outbound {tag}"
                )));
            }
        }
    }

    if let Some(controller) = clash_controller {
        let host = controller
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(controller);
        let host = host.trim().trim_matches(|c| c == '[' || c == ']');
        if !is_loopback_host(host) {
            return Err(ConfigError::invalid(format!(
                "/experimental/clash_api/external_controller: must be loopback, got {controller}"
            )));
        }
    }
    Ok(())
}

fn validate_intent_inbounds(inbounds: &[Value], intent: CaptureIntent) -> Result<(), ConfigError> {
    let tun_count = inbounds
        .iter()
        .filter(|i| i.get("type").and_then(|v| v.as_str()) == Some("tun"))
        .count();
    let mixed_count = inbounds
        .iter()
        .filter(|i| i.get("type").and_then(|v| v.as_str()) == Some("mixed"))
        .count();
    match intent {
        CaptureIntent::Diagnostic => {
            if tun_count != 0 {
                return Err(ConfigError::invalid(
                    "Diagnostic config must not contain a tun inbound",
                ));
            }
        }
        CaptureIntent::Tun => {
            if tun_count != 1 {
                return Err(ConfigError::invalid(
                    "Tun config must contain exactly one tun inbound",
                ));
            }
            if mixed_count != 1 {
                return Err(ConfigError::invalid(
                    "Tun config must keep the mixed inbound (diagnostic access)",
                ));
            }
        }
    }
    Ok(())
}

/// Structural intent validation (`docs/tun.md`): a `Diagnostic` config must never
/// contain a TUN inbound, and a `Tun` activation config must carry exactly one
/// TUN inbound plus the Mixed inbound. A Mixed-only config is never accepted as
/// a TUN activation config.
pub fn validate_config_for_intent(
    config: &Value,
    intent: CaptureIntent,
) -> Result<(), ConfigError> {
    validate_config(config)?;
    let inbounds = config
        .get("inbounds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ConfigError::invalid("/inbounds: missing inbounds array"))?;
    validate_intent_inbounds(inbounds, intent)
}

pub fn validate_runtime_config_for_intent(
    config: &RuntimeConfig,
    intent: CaptureIntent,
) -> Result<(), ConfigError> {
    validate_runtime_config(config)?;
    validate_intent_inbounds(&config.inbounds, intent)
}

pub fn config_to_pretty_json<T: serde::Serialize>(config: &T) -> Result<String, ConfigError> {
    Ok(serde_json::to_string_pretty(config)?)
}

/// Write `config.json`, moving any previous file to `config.json.bak`.
pub fn write_runtime_config_file<T: serde::Serialize>(
    config_path: &Path,
    bak_path: &Path,
    config: &T,
) -> Result<(), ConfigError> {
    let rendered = config_to_pretty_json(config)?;
    write_runtime_config_bytes(config_path, bak_path, &rendered)
}

/// Write pre-rendered config text to `config.json`, moving any previous file
/// to `config.json.bak`. Callers that already serialized for change detection
/// skip a second serialization.
pub fn write_runtime_config_bytes(
    config_path: &Path,
    bak_path: &Path,
    rendered: &str,
) -> Result<(), ConfigError> {
    if config_path.exists() {
        if let Some(parent) = bak_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::read(config_path)?;
        write_bytes_atomic(bak_path, &bytes)?;
    }
    write_bytes_atomic(config_path, rendered.as_bytes())
}

/// Restore `config.json` from `config.json.bak` after a failed reload.
/// Returns `true` when the backup file existed and was copied.
pub fn restore_runtime_config_from_bak(
    config_path: &Path,
    bak_path: &Path,
) -> Result<bool, ConfigError> {
    if !bak_path.is_file() {
        return Ok(false);
    }
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = fs::read(bak_path)?;
    write_bytes_atomic(config_path, &bytes)?;
    Ok(true)
}

pub use crate::share::{share_singbox_config, share_singbox_document};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no outbounds to build config from")]
    EmptyOutbounds,
    #[error("invalid config: {0}")]
    Invalid(String),
    #[error("invalid route: {0}")]
    RouteInvalid(String),
    #[error("tun unavailable: {0}")]
    TunUnavailable(String),
    #[error("invalid tun settings: {0}")]
    TunInvalid(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl ConfigError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

#[cfg(test)]
pub(crate) fn build_runtime_json(input: &BuildInput) -> Result<Value, ConfigError> {
    Ok(build_runtime_config(input)?.to_json_value()?)
}

#[cfg(test)]
#[path = "build_tests.rs"]
mod build_tests;
